//! Reading a stopped task's memory: a path, an address, an `argv`. Each read is one `process_vm_readv` on the tid, so
//! it reads the memory the task has now, never the memory of a descriptor that was opened before an `exec` (F1: a
//! `posix_spawn` child shares its parent's memory until its `execve`, and a cached `/proc/<pid>/mem` file keeps the old
//! memory after it). One page at a time, so an unmapped next page never fails a string that ends before it.

use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use crate::event::SockAddr;

/// The longest path a call takes, with its NUL.
pub(crate) const PATH_MAX: usize = 4096;
/// The most of `argv` that is read: entries and bytes.
const ARGV_ENTRIES_MAX: usize = 8192;
const ARGV_BYTES_MAX: usize = 1 << 20;
const PAGE: u64 = 4096;

/// Why a read of the task's memory gave nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// The address is not mapped, or the task may not be read.
    Fault,
    /// The string has no end within `PATH_MAX`.
    TooLong,
}

/// Up to `buf.len()` bytes at `addr` in task `tid`; the part that `process_vm_readv` gave.
fn vm_read(tid: u32, addr: u64, buf: &mut [u8]) -> io::Result<usize> {
    let local = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    let remote = libc::iovec {
        iov_base: addr as usize as *mut libc::c_void,
        iov_len: buf.len(),
    };
    // SAFETY: two iovecs that name `buf` and the other task's range; the kernel checks the remote range.
    let n = unsafe { libc::process_vm_readv(tid as libc::pid_t, &local, 1, &remote, 1, 0) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// The NUL-terminated string at `addr`, without its NUL.
pub(crate) fn read_cstr(tid: u32, mut addr: u64) -> Result<Vec<u8>, ReadError> {
    let mut out = Vec::with_capacity(128);
    let mut buf = [0u8; 256];
    while out.len() < PATH_MAX {
        // never across a page: the next page may be unmapped
        let room = (PAGE - (addr % PAGE)) as usize;
        let want = room.min(buf.len()).min(PATH_MAX - out.len());
        let n = vm_read(tid, addr, &mut buf[..want]).map_err(|_| ReadError::Fault)?;
        if n == 0 {
            return Err(ReadError::Fault);
        }
        if let Some(z) = buf[..n].iter().position(|&b| b == 0) {
            out.extend_from_slice(&buf[..z]);
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        addr += n as u64;
    }
    Err(ReadError::TooLong)
}

/// Exactly `len` bytes at `addr` (read page by page).
pub(crate) fn read_bytes(tid: u32, mut addr: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    let mut at = 0;
    while at < len {
        let room = (PAGE - (addr % PAGE)) as usize;
        let want = room.min(len - at);
        let n = vm_read(tid, addr, &mut out[at..at + want]).ok()?;
        if n == 0 {
            return None;
        }
        at += n;
        addr += n as u64;
    }
    Some(out)
}

pub(crate) fn read_u64(tid: u32, addr: u64) -> Option<u64> {
    let b = read_bytes(tid, addr, 8)?;
    Some(u64::from_ne_bytes(b.try_into().ok()?))
}

/// The strings of the `argv` array at `addr`, up to the limits; `None` when the array cannot be read at all.
pub(crate) fn read_argv(tid: u32, addr: u64) -> Option<Vec<OsString>> {
    if addr == 0 {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut bytes = 0;
    for i in 0..ARGV_ENTRIES_MAX as u64 {
        let ptr = read_u64(tid, addr + 8 * i)?;
        if ptr == 0 {
            break;
        }
        let Ok(s) = read_cstr(tid, ptr) else { break };
        bytes += s.len();
        out.push(OsString::from_vec(s));
        if bytes > ARGV_BYTES_MAX {
            break;
        }
    }
    Some(out)
}

const AF_UNIX: u16 = 1;
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
/// `sizeof(struct sockaddr_un)`, the largest address that is read.
const SOCKADDR_MAX: usize = 128;

/// The address that a socket call names, from the `len` bytes the task passed.
pub(crate) fn parse_sockaddr(b: &[u8]) -> SockAddr {
    let family = match b {
        [lo, hi, ..] => u16::from_ne_bytes([*lo, *hi]),
        _ => return SockAddr::Other(0),
    };
    match family {
        AF_UNIX => {
            let path = &b[2..];
            match path.first() {
                None => SockAddr::Other(AF_UNIX),
                Some(0) => SockAddr::Abstract(path[1..].to_vec()),
                Some(_) => {
                    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                    SockAddr::Unix(PathBuf::from(OsString::from_vec(path[..end].to_vec())))
                }
            }
        }
        AF_INET if b.len() >= 8 => {
            let port = u16::from_be_bytes([b[2], b[3]]);
            let ip = Ipv4Addr::new(b[4], b[5], b[6], b[7]);
            SockAddr::Inet(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        AF_INET6 if b.len() >= 28 => {
            let port = u16::from_be_bytes([b[2], b[3]]);
            let flow = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
            let mut ip = [0u8; 16];
            ip.copy_from_slice(&b[8..24]);
            let scope = u32::from_ne_bytes([b[24], b[25], b[26], b[27]]);
            SockAddr::Inet(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(ip),
                port,
                flow,
                scope,
            )))
        }
        other => SockAddr::Other(other),
    }
}

/// The address that a `connect`, `bind` or `sendto` names: `len` bytes at `addr`.
pub(crate) fn read_sockaddr(tid: u32, addr: u64, len: u64) -> Option<SockAddr> {
    if addr == 0 {
        return None;
    }
    let len = usize::try_from(len).ok()?.min(SOCKADDR_MAX);
    Some(parse_sockaddr(&read_bytes(tid, addr, len)?))
}

/// The address of a `sendmsg`: `msg_name` and `msg_namelen` of the `msghdr` at `addr`.
pub(crate) fn read_msg_name(tid: u32, addr: u64) -> Option<SockAddr> {
    let hdr = read_bytes(tid, addr, 16)?;
    let name = u64::from_ne_bytes(hdr[..8].try_into().ok()?);
    let len = u32::from_ne_bytes(hdr[8..12].try_into().ok()?);
    read_sockaddr(tid, name, u64::from(len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn me() -> u32 {
        rustix::thread::gettid().as_raw_nonzero().get() as u32
    }

    fn at(p: &CString) -> u64 {
        p.as_ptr() as usize as u64
    }

    #[test]
    fn a_string_is_read_from_the_tasks_memory() {
        let s = CString::new("/work/a b/ä.rs").unwrap();
        assert_eq!(read_cstr(me(), at(&s)).unwrap(), s.as_bytes());
        let empty = CString::new("").unwrap();
        assert_eq!(read_cstr(me(), at(&empty)).unwrap(), b"");
    }

    #[test]
    fn a_string_with_no_end_is_too_long_and_an_unmapped_address_is_a_fault() {
        let long = vec![b'a'; PATH_MAX + 100];
        let long = CString::new(long).unwrap();
        assert_eq!(read_cstr(me(), at(&long)), Err(ReadError::TooLong));
        assert_eq!(read_cstr(me(), 8), Err(ReadError::Fault));
        // a path of exactly PATH_MAX - 1 bytes and its NUL is a path
        let max = CString::new(vec![b'b'; PATH_MAX - 1]).unwrap();
        assert_eq!(read_cstr(me(), at(&max)).unwrap().len(), PATH_MAX - 1);
    }

    /// A string that ends before an unmapped page is read, though a read across the page would fail.
    #[test]
    fn a_string_at_the_end_of_the_last_mapped_page_is_read() {
        // SAFETY: a private anonymous mapping of two pages; the second is unmapped again; nothing else uses it.
        unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                2 * PAGE as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            let base = p.cast::<u8>();
            assert_eq!(
                libc::munmap(base.add(PAGE as usize).cast(), PAGE as usize),
                0
            );
            let text = b"/tail\0";
            let start = base.add(PAGE as usize - text.len());
            std::ptr::copy_nonoverlapping(text.as_ptr(), start, text.len());
            let got = read_cstr(me(), start as usize as u64);
            assert_eq!(libc::munmap(base.cast(), PAGE as usize), 0);
            assert_eq!(got.unwrap(), b"/tail");
        }
    }

    #[test]
    fn argv_is_read_up_to_its_null() {
        let a = CString::new("cargo").unwrap();
        let b = CString::new("nextest").unwrap();
        let arr: [u64; 3] = [at(&a), at(&b), 0];
        let got = read_argv(me(), arr.as_ptr() as usize as u64).unwrap();
        assert_eq!(
            got,
            vec![OsString::from("cargo"), OsString::from("nextest")]
        );
        assert_eq!(read_argv(me(), 0).unwrap(), Vec::<OsString>::new());
    }

    #[test]
    fn addresses_parse_by_family() {
        let mut un = vec![1u8, 0];
        un.extend_from_slice(b"/tmp/s.sock\0\0\0");
        assert_eq!(parse_sockaddr(&un), SockAddr::Unix("/tmp/s.sock".into()));
        let mut abs = vec![1u8, 0, 0];
        abs.extend_from_slice(b"njos");
        assert_eq!(parse_sockaddr(&abs), SockAddr::Abstract(b"njos".to_vec()));
        assert_eq!(parse_sockaddr(&[1, 0]), SockAddr::Other(1));
        let v4 = [2u8, 0, 0x1f, 0x90, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            parse_sockaddr(&v4),
            SockAddr::Inet("127.0.0.1:8080".parse().unwrap())
        );
        let mut v6 = vec![10u8, 0, 0x1f, 0x90, 0, 0, 0, 0];
        v6.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        v6.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            parse_sockaddr(&v6),
            SockAddr::Inet("[::1]:8080".parse().unwrap())
        );
        assert_eq!(parse_sockaddr(&[16, 0, 1, 2]), SockAddr::Other(16));
        assert_eq!(parse_sockaddr(&[]), SockAddr::Other(0));
    }
}
