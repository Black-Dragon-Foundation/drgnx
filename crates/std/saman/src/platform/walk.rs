//! The trace of a poll, where the build has it (Linux with glibc).

use super::Trace;
use std::ffi::{c_int, c_void};
use std::ops::Range;

pub const BUILT_IN: bool = true;

/// The most frames kept of one wait.
const DEPTH: usize = 96;

/// No page of memory is smaller than this on the targets.
const PAGE: usize = 4096;

/// POLL run under tokio's `trace_with`: its result, and the frames of each of tokio's waits that it reached, down to the
/// function ROOT.
pub fn traced<R>(root: *const (), poll: impl FnOnce() -> R) -> (R, Vec<Trace>) {
    let mut waits = Vec::new();
    let out = tokio::runtime::dump::trace_with(poll, |leaf| {
        waits.push(frames(leaf.trace_leaf_addr, root));
    });
    (out, waits)
}

/// The return addresses between tokio's function LEAF and ROOT. It runs on a worker: addresses only, never a name.
fn frames(leaf: *const c_void, root: *const ()) -> Trace {
    let mut out = Trace::with_capacity(DEPTH);
    let mut inside = false;
    // SAFETY: the unsynchronized walk reads this thread's own stack and changes nothing that another thread reads. The
    // lock that it leaves out orders the crate's name reader, which is not called here.
    unsafe {
        backtrace::trace_unsynchronized(|frame| {
            let function = frame.symbol_address().cast_const();
            if std::ptr::eq(function, root.cast()) {
                return false;
            }
            if inside {
                out.push(frame.ip() as usize);
            }
            inside |= std::ptr::eq(function, leaf);
            out.len() < DEPTH
        });
    }
    out
}

/// The unwind tables read into memory, and the unwinder's one-time set-up, on the calling thread. It waits for the disk.
pub fn read_tables() {
    // the two ends of each piece: no page has neither
    for piece in tables().chunks(PAGE) {
        std::hint::black_box((piece.first().copied(), piece.last().copied()));
    }
    // SAFETY: as in `frames`.
    unsafe { backtrace::trace_unsynchronized(|_| false) };
}

/// The unwind tables of the module (the program, in each build of ours) that this code is in; empty when it has none.
pub fn tables() -> &'static [u8] {
    let mut found: &'static [u8] = &[];
    // SAFETY: the loader calls `look` on this thread, before it returns, with this pointer to `found`.
    unsafe { libc::dl_iterate_phdr(Some(look), (&raw mut found).cast()) };
    found
}

/// The loader's callback: FOUND gets the tables when the module of INFO is the one that this code is in.
unsafe extern "C" fn look(
    info: *mut libc::dl_phdr_info,
    _size: libc::size_t,
    found: *mut c_void,
) -> c_int {
    // SAFETY: the loader gives a whole record, whose program headers are in memory while the call lasts.
    let (base, headers) = unsafe {
        let info = &*info;
        if info.dlpi_phdr.is_null() {
            return 0;
        }
        let count = usize::from(info.dlpi_phnum);
        (
            info.dlpi_addr,
            std::slice::from_raw_parts(info.dlpi_phdr, count),
        )
    };
    let here = (look as *const ()).addr() as u64;
    let Some(at) = range(base, headers, here) else {
        return 0;
    };
    let start = at.start as usize as *const u8;
    let len = (at.end - at.start) as usize;
    // SAFETY: FOUND is the slice of `tables`, which nothing else uses during the call. The bytes are of a segment that
    // the loader mapped from the file to be read only, in the module that runs this code: it is never unloaded.
    unsafe { *found.cast::<&'static [u8]>() = std::slice::from_raw_parts(start, len) };
    1
}

/// Where the unwind tables are in a module loaded at BASE with these program HEADERS: from the start of the index
/// (`.eh_frame_hdr`) to the end of its segment, which holds the table (`.eh_frame`) after it. None for a module that has
/// no index, or that the address HERE is not in.
fn range(base: u64, headers: &[libc::Elf64_Phdr], here: u64) -> Option<Range<u64>> {
    let segment = |at: u64| {
        headers
            .iter()
            .filter(|h| h.p_type == libc::PT_LOAD)
            .map(|h| h.p_vaddr..h.p_vaddr + h.p_filesz)
            .find(|segment| segment.contains(&at))
    };
    segment(here.checked_sub(base)?)?;
    let index = headers.iter().find(|h| h.p_type == libc::PT_GNU_EH_FRAME)?;
    let end = segment(index.p_vaddr)?.end;
    Some(base + index.p_vaddr..base + end)
}

/// The functions at the return address IP, the innermost first, each with its place in the source when that is known.
pub fn names(ip: usize) -> Vec<String> {
    let mut out = Vec::new();
    // the address is after the call: `resolve` itself goes one byte back, into it
    backtrace::resolve(ip as *mut c_void, |symbol| {
        let Some(name) = symbol.name() else { return };
        out.push(match (symbol.filename(), symbol.lineno()) {
            (Some(file), Some(line)) => format!("{name:#} at {}:{line}", file.display()),
            _ => format!("{name:#}"),
        });
    });
    out
}
