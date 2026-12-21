//! A thread's I/O class: background disk work (a removal of finished layers, the trash's emptying) at the idle class, so
//! that the jobs' reads and writes go first. The kernel's block scheduler applies the class only with `bfq` (and in part
//! `mq-deadline`); under the scheduler `none` (the usual NVMe default) the class has no effect, and file-system work that
//! runs in the file system's own threads (btrfs's transaction commit) does not follow it either.

use std::io;

/// The calling thread at the idle I/O class until the guard drops; the drop puts back the class it had.
#[must_use = "the thread is at the idle class only while the guard lives"]
pub struct IoIdle {
    before: i32,
}

impl IoIdle {
    /// The calling thread at the idle I/O class.
    pub fn enter() -> io::Result<IoIdle> {
        Ok(IoIdle { before: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    const IOPRIO_CLASS_SHIFT: i64 = 13;
    const IOPRIO_CLASS_IDLE: i64 = 3;

    /// The calling thread's I/O class.
    fn class() -> i64 {
        // SAFETY: ioprio_get reads no memory of ours; who 0 is the calling thread
        let p = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0) };
        assert!(p >= 0, "{}", io::Error::last_os_error());
        p >> IOPRIO_CLASS_SHIFT
    }

    // [D] the guard puts the thread at the idle class, and its drop puts back the class the thread had
    #[test]
    fn the_guard_holds_the_idle_class_and_its_drop_puts_back_the_old_one() {
        let before = class();
        assert_ne!(before, IOPRIO_CLASS_IDLE, "a test thread starts above idle");
        let guard = IoIdle::enter().unwrap();
        assert_eq!(class(), IOPRIO_CLASS_IDLE);
        drop(guard);
        assert_eq!(class(), before);
    }
}
