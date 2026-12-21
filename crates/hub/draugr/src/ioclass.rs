//! A thread's I/O class: background disk work (a removal of finished layers, the trash's emptying) at the idle class, so
//! that the jobs' reads and writes go first. The kernel's block scheduler applies the class only with `bfq` (and in part
//! `mq-deadline`); under the scheduler `none` (the usual NVMe default) the class has no effect, and file-system work that
//! runs in the file system's own threads (btrfs's transaction commit) does not follow it either. Elsewhere than Linux the
//! guard changes nothing.

use std::io;

/// The calling thread at the idle I/O class until the guard drops; the drop puts back the class it had.
#[must_use = "the thread is at the idle class only while the guard lives"]
pub struct IoIdle {
    /// The thread's I/O priority value before.
    #[cfg(target_os = "linux")]
    before: i64,
}

#[cfg(target_os = "linux")]
mod sys {
    use std::io;

    /// `IOPRIO_WHO_PROCESS`: with who 0, the calling thread.
    const WHO_PROCESS: libc::c_long = 1;
    /// The class's place in an I/O priority value.
    pub const CLASS_SHIFT: i64 = 13;
    /// `IOPRIO_CLASS_IDLE`.
    pub const CLASS_IDLE: i64 = 3;

    /// The calling thread's I/O priority value.
    pub fn get() -> io::Result<i64> {
        // SAFETY: ioprio_get reads no memory of ours; who 0 is the calling thread
        let p = unsafe { libc::syscall(libc::SYS_ioprio_get, WHO_PROCESS, 0) };
        if p < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(p)
    }

    /// The calling thread's I/O priority value set to P.
    pub fn set(p: i64) -> io::Result<()> {
        // SAFETY: ioprio_set reads no memory of ours; who 0 is the calling thread
        if unsafe { libc::syscall(libc::SYS_ioprio_set, WHO_PROCESS, 0, p) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl IoIdle {
    /// The calling thread at the idle I/O class.
    #[cfg(target_os = "linux")]
    pub fn enter() -> io::Result<IoIdle> {
        let before = sys::get()?;
        sys::set(sys::CLASS_IDLE << sys::CLASS_SHIFT)?;
        Ok(IoIdle { before })
    }

    /// No I/O class here: the guard changes nothing.
    #[cfg(not(target_os = "linux"))]
    pub fn enter() -> io::Result<IoIdle> {
        Ok(IoIdle {})
    }
}

impl Drop for IoIdle {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Err(e) = sys::set(self.before) {
            tracing::warn!(error = %e, "the thread's I/O class is not put back");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The calling thread's I/O class.
    fn class() -> i64 {
        sys::get().unwrap() >> sys::CLASS_SHIFT
    }

    // [D] the guard puts the thread at the idle class, and its drop puts back the class the thread had
    #[test]
    fn the_guard_holds_the_idle_class_and_its_drop_puts_back_the_old_one() {
        let before = class();
        assert_ne!(before, sys::CLASS_IDLE, "a test thread starts above idle");
        let guard = IoIdle::enter().unwrap();
        assert_eq!(class(), sys::CLASS_IDLE);
        drop(guard);
        assert_eq!(class(), before);
    }
}
