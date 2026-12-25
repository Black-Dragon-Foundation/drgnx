//! The memory that this process's allocator keeps after it was freed. The hub, the runners' service and the search
//! service are long-lived processes with many threads; glibc gives each thread group an arena of its own and keeps what
//! is freed in it, so at 20,000 vectors a search held 147 MiB where 40 MiB were in use (measured 2026-12-25; with two
//! arenas 96 MiB, and the index and a question took the same time). Two answers, both only of the glibc allocator:
//! [`limit_arenas`] once, at a process's start, and [`trim`] at an event that freed much (a pass or a merge that ended,
//! a project that closed). Where there is no such allocator both say [`villa::Kind::Unavailable`].

/// The arenas of a long-lived process of the hub.
pub const ARENAS: i32 = 2;

/// The allocator makes at most [`ARENAS`] arenas from now on. Call it before the process has threads: an arena that a
/// thread already has stays.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn limit_arenas() -> villa::Result<()> {
    // SAFETY: it sets a number of the allocator's own.
    match unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENAS) } {
        0 => Err(villa::Error::unavailable(
            "the allocator did not take a limit of arenas",
        )),
        _ => Ok(()),
    }
}

/// The free pages of every arena go back to the system. It holds each arena's lock in turn: about 10 ms at 150 MiB, so
/// call it on a thread that may block.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim() -> villa::Result<()> {
    // SAFETY: it only gives free pages back.
    unsafe { libc::malloc_trim(0) };
    Ok(())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn not_here() -> villa::Error {
    villa::Error::unavailable("this system's allocator has no such call")
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_arenas() -> villa::Result<()> {
    Err(not_here())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim() -> villa::Result<()> {
    Err(not_here())
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn the_allocator_of_this_system_takes_both_calls() {
        super::limit_arenas().unwrap();
        super::trim().unwrap();
    }

    #[test]
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    fn a_system_without_the_calls_says_so() {
        for r in [super::limit_arenas(), super::trim()] {
            assert_eq!(r.unwrap_err().kind(), villa::Kind::Unavailable);
        }
    }
}
