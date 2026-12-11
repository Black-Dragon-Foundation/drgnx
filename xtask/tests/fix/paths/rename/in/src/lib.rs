use std::fs::{self, File};
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;
use std::time::Duration;

// the owners' functions, as the rule names them (no token here: the rule alone only names the path)
pub mod eitri {
    pub mod fs {
        use std::io;
        use std::path::Path;

        pub fn create_dir_all(_p: impl AsRef<Path>) -> io::Result<()> {
            Ok(())
        }

        pub fn remove_file(_p: impl AsRef<Path>) -> io::Result<()> {
            Ok(())
        }

        pub fn open(_p: impl AsRef<Path>) -> io::Result<std::fs::File> {
            Err(io::Error::other("fixture"))
        }

        pub fn present(_p: impl AsRef<Path>) -> bool {
            true
        }

        pub fn is_dir(_p: impl AsRef<Path>) -> bool {
            true
        }
    }
}

pub mod saman {
    use std::sync::mpsc::{Receiver, RecvError, RecvTimeoutError};
    use std::thread::JoinHandle;
    use std::time::Duration;

    pub fn join<T>(_h: JoinHandle<T>) -> std::thread::Result<T> {
        Err(Box::new("fixture"))
    }

    pub fn recv<T>(_rx: &Receiver<T>) -> Result<T, RecvError> {
        Err(RecvError)
    }

    pub fn recv_timeout<T>(_rx: &Receiver<T>, _within: Duration) -> Result<T, RecvTimeoutError> {
        Err(RecvTimeoutError::Timeout)
    }
}

// a path call, a call through an imported module, a call through an imported type: the imports go with them
pub fn setup(dir: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    fs::remove_file(dir)?;
    let _file = File::open(dir)?;
    Ok(())
}

// method calls: the receiver becomes the first argument, borrowed where the method borrowed it
pub fn waits(h: JoinHandle<u8>, rx: &Receiver<u8>, own: Receiver<u8>) {
    drop(h.join());
    drop(own.recv());
    drop(rx.recv_timeout(Duration::ZERO));
}

// the questions of a path: the receiver is borrowed, and the borrow goes where the receiver is a reference already
pub fn asks(p: &std::path::Path, own: std::path::PathBuf) -> bool {
    p.exists() && own.is_dir()
}

// a banned function that is not called is left for a hand fix
pub fn value() -> fn(String) -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata
}
