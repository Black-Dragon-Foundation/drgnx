//! One `wl_shm` buffer: a sealed memfd with a page-aligned size, mapped for the host to draw into, with a
//! `wl_shm_pool` made for it alone (destroyed right after its buffer exists) and the `wl_buffer` on the reader queue,
//! so `release` runs on the reader thread.  The memfd is kept: after a reconnect the buffer gets a new `wl_buffer` from
//! it (`remake`), and a content layer's ring buffer gives the pages of rows far from the view back (`punch`).

use crate::wayland::MainState;
use crate::wayland::reader::ReaderState;
use glitnir::pool::Memory;
use rustix::fs::{
    FallocateFlags, MemfdFlags, SealFlags, fallocate, fcntl_add_seals, ftruncate, memfd_create,
};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::Arc;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::{Dispatch, QueueHandle};

/// The compositor's side of a buffer, which belongs to the host's thread, and a hold on its memory.
pub struct ShmBuf {
    pub buffer: WlBuffer,
    pub w: i32,
    pub h: i32,
    pub stride: i32,
    /// The mapping's length, and the memfd's size: a multiple of the page size.
    pub len: usize,
    map: Arc<Mapping>,
    /// A content layer's ring buffer (`punch` and `blocks` apply).
    ring: bool,
}

/// The memory of a buffer, counted: whoever still paints into it or reads from it keeps it mapped.
struct Mapping {
    ptr: NonNull<u32>,
    len: usize,
    /// The memfd.
    fd: OwnedFd,
}

// SAFETY: the mapping is plain shared memory, written by one thread at a time: a window's buffer by who has its lease, a
// content layer's by the host.  The reader thread never uses the pointer.
unsafe impl Send for Mapping {}
// SAFETY: as above; shared references only read the mapping or punch pages outside every source rectangle.
unsafe impl Sync for Mapping {}

fn page_size() -> usize {
    // SAFETY: sysconf has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if n > 0 { n as usize } else { 4096 }
}

impl ShmBuf {
    /// A buffer of `w` x `h` ARGB8888 pixels.  `stride` is a multiple of 256 bytes.  `InvalidInput` when the buffer
    /// would not fit the protocol's pool size (an int32: under 2 GiB).
    pub fn create<U: Send + Sync + 'static>(
        shm: &WlShm,
        qh: &QueueHandle<MainState>,
        rqh: &QueueHandle<ReaderState>,
        w: i32,
        h: i32,
        data: U,
    ) -> std::io::Result<ShmBuf>
    where
        ReaderState: Dispatch<WlBuffer, U>,
    {
        Self::make(shm, qh, rqh, w, h, data, false)
    }

    /// `create`, keeping the memfd for `punch`: a content layer's ring buffer.
    pub fn create_ring<U: Send + Sync + 'static>(
        shm: &WlShm,
        qh: &QueueHandle<MainState>,
        rqh: &QueueHandle<ReaderState>,
        w: i32,
        h: i32,
        data: U,
    ) -> std::io::Result<ShmBuf>
    where
        ReaderState: Dispatch<WlBuffer, U>,
    {
        Self::make(shm, qh, rqh, w, h, data, true)
    }

    fn make<U: Send + Sync + 'static>(
        shm: &WlShm,
        qh: &QueueHandle<MainState>,
        rqh: &QueueHandle<ReaderState>,
        w: i32,
        h: i32,
        data: U,
        ring: bool,
    ) -> std::io::Result<ShmBuf>
    where
        ReaderState: Dispatch<WlBuffer, U>,
    {
        let bad = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
        // `stride_for` computes 4 w + 255 in an i32
        if w <= 0 || h <= 0 || w > (i32::MAX - 255) / 4 {
            return Err(bad());
        }
        let stride = glitnir::pool::stride_for(w);
        let page = page_size();
        let len = (stride as usize)
            .checked_mul(h as usize)
            .map(|n| n.div_ceil(page) * page)
            .filter(|&n| i32::try_from(n).is_ok())
            .ok_or_else(bad)?;
        let fd = memfd_create(
            "nhshell-buffer",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?;
        ftruncate(&fd, len as u64)?;
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW)?;
        // SAFETY: a fresh shared mapping of the whole file; it is unmapped in `Mapping`'s `Drop`.
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };
        let ptr = NonNull::new(ptr.cast()).ok_or_else(bad)?;
        let buffer = Self::wl_buffer(&fd, len, w, h, stride, shm, qh, rqh, data);
        Ok(ShmBuf {
            buffer,
            w,
            h,
            stride,
            len,
            map: Arc::new(Mapping { ptr, len, fd }),
            ring,
        })
    }

    /// A `wl_buffer` over the whole of `fd`, through a `wl_shm_pool` made for it alone (destroyed at once).
    #[allow(clippy::too_many_arguments)]
    fn wl_buffer<U: Send + Sync + 'static>(
        fd: &OwnedFd,
        len: usize,
        w: i32,
        h: i32,
        stride: i32,
        shm: &WlShm,
        qh: &QueueHandle<MainState>,
        rqh: &QueueHandle<ReaderState>,
        data: U,
    ) -> WlBuffer
    where
        ReaderState: Dispatch<WlBuffer, U>,
    {
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, Format::Argb8888, rqh, data);
        pool.destroy();
        buffer
    }

    /// The connection was made again: a new `wl_buffer` on `shm` from the same memfd, so the pixels stay.  The old one
    /// belonged to the old connection and goes without a request.
    pub fn remake<U: Send + Sync + 'static>(
        &mut self,
        shm: &WlShm,
        qh: &QueueHandle<MainState>,
        rqh: &QueueHandle<ReaderState>,
        data: U,
    ) where
        ReaderState: Dispatch<WlBuffer, U>,
    {
        self.buffer = Self::wl_buffer(
            &self.map.fd,
            self.len,
            self.w,
            self.h,
            self.stride,
            shm,
            qh,
            rqh,
            data,
        );
    }

    pub fn pixels(&self) -> *mut u8 {
        self.map.ptr.as_ptr().cast()
    }

    /// The mapping for the window's pool ([`glitnir::pool`]): it stays until the last hold on it ends, also when this
    /// buffer has gone.
    pub fn memory(&self) -> Memory {
        // SAFETY: the mapping has `stride * h` bytes, page-aligned, until the last `Arc` of it is dropped.  The words of a
        // buffer in a pool are reached through the pool's leases alone (`pixels` is for the buffers of the OS layers).
        unsafe {
            Memory::new(
                self.map.ptr,
                self.stride as usize / 4,
                (self.w, self.h),
                Arc::clone(&self.map),
            )
        }
    }

    /// Give back the pages that lie wholly inside rows `from..to` (a ring buffer's; they read as zeros after).
    pub fn punch(&self, from: i32, to: i32) {
        if !self.ring {
            return;
        }
        let fd = &self.map.fd;
        let page = page_size();
        let row = |r: i32| (r.clamp(0, self.h) as usize * self.stride as usize).min(self.len);
        let (start, end) = (row(from).next_multiple_of(page), row(to) / page * page);
        if end > start {
            let _no_preallocation_is_fine = fallocate(
                fd,
                FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE,
                start as u64,
                (end - start) as u64,
            );
        }
    }

    /// The memfd's resident 512-byte blocks (a ring buffer's; 0 for another).
    pub fn blocks(&self) -> u64 {
        if !self.ring {
            return 0;
        }
        let fd = &self.map.fd;
        // SAFETY: `fd` is open, and `st` a zeroed, writable stat (all-zero is a valid value of it).
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(fd.as_raw_fd(), &mut st) != 0 {
                return 0;
            }
            st.st_blocks as u64
        }
    }
}

impl Drop for ShmBuf {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` are the mapping made in `create`, unmapped once.
        unsafe {
            let _unmap_failed_nothing_to_do = munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}
