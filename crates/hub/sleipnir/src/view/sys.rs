//! The syscall seam of `drgnx-view` (`docs/develop/sleipnir.md`, "The view"). The wrapper makes its mounts, writes its id
//! maps and starts the test through [`Sys`], so a test can give a fake and the real calls stay in this one file. The
//! probe needs only [`Ns`] (a user and mount namespace), so its fake is three methods.
//!
//! The real calls are the kernel's own: no staging folder and no `remount`. A folder of the full tree is cloned as a
//! detached mount (`open_tree`), made read-only on the clone (`mount_setattr`, which sets that one flag and leaves the
//! locked flags of the container's mounts as they are), and moved (`move_mount`) onto its place in a fresh tmpfs.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `CLONE_NEWUSER | CLONE_NEWNS`: the namespaces of a view.
pub const NEW_USER_AND_MOUNT: i32 = libc::CLONE_NEWUSER | libc::CLONE_NEWNS;

/// One capability set of the three the kernel gives per thread (the low and the high 32 bits of each).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapSets {
    pub effective: [u32; 2],
    pub permitted: [u32; 2],
    pub inheritable: [u32; 2],
    /// The bounding set (one bit for each capability): a new user namespace starts it full, so it is put back.
    pub bounding: u64,
}

/// What the probe needs of the machine: a namespace, a file write and the caller's ids.
pub trait Ns {
    fn unshare(&self, flags: i32) -> io::Result<()>;
    fn write_file(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    /// The real uid and gid.
    fn ids(&self) -> (u32, u32);
}

/// What the wrapper needs of the machine.
pub trait Sys: Ns {
    fn read_file(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn open_read(&self, path: &Path) -> io::Result<File>;
    /// Makes the file at PATH with BYTES; `AlreadyExists` when it is there (the first writer's bytes stay).
    fn create_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    /// Makes PATH hold BYTES in one step: a new file at a temporary name beside it, then renamed over PATH, so a reader
    /// sees the old bytes or the new ones, never a part (no temporary file stays when it fails).
    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn getcwd(&self) -> io::Result<PathBuf>;
    fn chdir(&self, path: &Path) -> io::Result<()>;
    fn is_dir(&self, path: &Path) -> bool;
    fn exists(&self, path: &Path) -> bool;
    /// Makes the mounts of the namespace private, so nothing of the view reaches the container.
    fn make_private(&self) -> io::Result<()>;
    /// A fresh tmpfs at TARGET with OPTIONS (`mode=0755`), read-only when RDONLY.
    fn tmpfs(&self, target: &Path, options: &str, rdonly: bool) -> io::Result<()>;
    /// Makes the tmpfs at TARGET read-only (its submounts keep their own flags).
    fn seal(&self, target: &Path) -> io::Result<()>;
    /// Clones the mount at SOURCE and every mount under it as a detached tree.
    fn clone_tree(&self, source: &Path) -> io::Result<Detached>;
    /// A detached clone of the entry REL of the detached tree TREE (a folder, a file or a mount point), read-only.
    fn clone_entry(&self, tree: &Detached, rel: &Path) -> io::Result<Detached>;
    /// Moves the detached mount D onto TARGET, which is made (a folder or a file, as D is) when it is not there.
    fn attach(&self, d: &Detached, target: &Path) -> io::Result<()>;
    /// Covers TARGET with an empty read-only tmpfs (a folder) or with `/dev/null` (a file).
    fn hide(&self, target: &Path) -> io::Result<()>;
    fn caps(&self) -> io::Result<CapSets>;
    fn set_caps(&self, caps: &CapSets) -> io::Result<()>;
    /// Marks every inherited descriptor above 2 close-on-exec.
    fn cloexec_inherited(&self) -> io::Result<()>;
    /// One line on stderr.
    fn note(&self, line: &str);
    /// `execveat` on the open program: it returns only with the error.
    fn exec_fd(&self, program: &File, args: &[std::ffi::OsString]) -> io::Error;
}

/// A mount that is made and not yet in a place: a file descriptor of the kernel's.
#[derive(Debug)]
pub struct Detached {
    fd: OwnedFd,
    pub is_dir: bool,
}

/// The real calls.
pub struct Real;

fn cstr(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a nul byte"))
}

fn check(rc: libc::c_long) -> io::Result<libc::c_long> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

fn check_int(rc: libc::c_int) -> io::Result<()> {
    check(libc::c_long::from(rc)).map(|_| ())
}

// the syscall numbers are the same on x86_64 and aarch64 (the unified table); libc has no wrappers for musl
const SYS_OPEN_TREE: libc::c_long = 428;
const SYS_MOVE_MOUNT: libc::c_long = 429;
const SYS_MOUNT_SETATTR: libc::c_long = 442;
const OPEN_TREE_CLONE: libc::c_uint = 1;
const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x4;
const MOUNT_ATTR_RDONLY: u64 = 0x1;
const AT_RECURSIVE: libc::c_uint = 0x8000;
const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
const CAP_V3: u32 = 0x2008_0522;

#[repr(C)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

impl Real {
    fn open_tree(&self, dirfd: RawFd, path: &Path, flags: libc::c_uint) -> io::Result<OwnedFd> {
        let c = cstr(path)?;
        // SAFETY: `c` is a nul-terminated path that outlives the call; the kernel returns a new descriptor or -1
        let fd = check(unsafe { libc::syscall(SYS_OPEN_TREE, dirfd, c.as_ptr(), flags) })?;
        // SAFETY: `fd` is a descriptor that the kernel just made and nothing else owns
        Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    fn set_rdonly(&self, fd: RawFd, recursive: bool) -> io::Result<()> {
        let attr = MountAttr {
            attr_set: MOUNT_ATTR_RDONLY,
            attr_clr: 0,
            propagation: 0,
            userns_fd: 0,
        };
        let flags = libc::AT_EMPTY_PATH as libc::c_uint | if recursive { AT_RECURSIVE } else { 0 };
        // SAFETY: `attr` is a live struct of the size that is passed; the path is an empty nul-terminated string
        check(unsafe {
            libc::syscall(
                SYS_MOUNT_SETATTR,
                fd,
                c"".as_ptr(),
                flags,
                &attr as *const MountAttr,
                std::mem::size_of::<MountAttr>(),
            )
        })
        .map(|_| ())
    }

    fn mount(
        &self,
        source: Option<&str>,
        target: &Path,
        fstype: Option<&str>,
        flags: libc::c_ulong,
        data: &str,
    ) -> io::Result<()> {
        let source = source.map(|s| CString::new(s).unwrap_or_default());
        let fstype = fstype.map(|s| CString::new(s).unwrap_or_default());
        let target = cstr(target)?;
        let data = CString::new(data).unwrap_or_default();
        // SAFETY: every pointer is to a nul-terminated string that outlives the call, or null where the call allows it
        check_int(unsafe {
            libc::mount(
                source.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                target.as_ptr(),
                fstype.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                flags,
                data.as_ptr().cast(),
            )
        })
    }

    fn mkdir_all(&self, path: &Path) -> io::Result<()> {
        let mut built = PathBuf::new();
        for part in path.components() {
            built.push(part);
            let c = cstr(&built)?;
            // SAFETY: `c` is a nul-terminated path; mkdir only reads it
            let rc = unsafe { libc::mkdir(c.as_ptr(), 0o755) };
            if rc != 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    fn touch(&self, path: &Path) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: `c` is a nul-terminated path; the descriptor is closed at once
        let fd = check(unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_CLOEXEC,
                0o644 as libc::c_uint,
            )
        } as libc::c_long)?;
        // SAFETY: `fd` was opened above and nothing else owns it
        drop(unsafe { OwnedFd::from_raw_fd(fd as RawFd) });
        Ok(())
    }
}

impl Ns for Real {
    fn unshare(&self, flags: i32) -> io::Result<()> {
        // SAFETY: unshare takes only the flags
        check_int(unsafe { libc::unshare(flags) })
    }

    fn write_file(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: `c` is a nul-terminated path
        let fd = check(
            unsafe { libc::open(c.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) } as libc::c_long,
        )?;
        // SAFETY: `fd` was opened above and nothing else owns it; File closes it
        let mut f = unsafe { File::from_raw_fd(fd as RawFd) };
        io::Write::write_all(&mut f, bytes)
    }

    fn ids(&self) -> (u32, u32) {
        // SAFETY: getuid and getgid take nothing and cannot fail
        unsafe { (libc::getuid(), libc::getgid()) }
    }
}

impl Sys for Real {
    fn read_file(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut f = self.open_read(path)?;
        let mut out = Vec::new();
        io::Read::read_to_end(&mut f, &mut out)?;
        Ok(out)
    }

    fn create_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: `c` is a nul-terminated path; the descriptor is owned by the File made from it
        let fd = check(unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                0o644 as libc::c_uint,
            )
        } as libc::c_long)?;
        // SAFETY: `fd` was opened above and nothing else owns it
        let mut f = File::from(unsafe { OwnedFd::from_raw_fd(fd as RawFd) });
        io::Write::write_all(&mut f, bytes)
    }

    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".tmp-{}", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let (from, to) = (cstr(&tmp)?, cstr(path)?);
        // a temporary file a killed wrapper of this pid left is ours to replace
        // SAFETY: `from` is a nul-terminated path
        unsafe { libc::unlink(from.as_ptr()) };
        let made = self.create_new(&tmp, bytes).and_then(|()| {
            // SAFETY: both are nul-terminated paths
            check_int(unsafe { libc::rename(from.as_ptr(), to.as_ptr()) })
        });
        if made.is_err() {
            // SAFETY: `from` is a nul-terminated path
            unsafe { libc::unlink(from.as_ptr()) };
        }
        made
    }

    fn open_read(&self, path: &Path) -> io::Result<File> {
        let c = cstr(path)?;
        // SAFETY: `c` is a nul-terminated path
        let fd = check(
            unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) } as libc::c_long,
        )?;
        // SAFETY: `fd` was opened above and nothing else owns it
        Ok(unsafe { File::from_raw_fd(fd as RawFd) })
    }

    fn getcwd(&self) -> io::Result<PathBuf> {
        let mut buf = vec![0u8; 4096];
        // SAFETY: the buffer is as long as the size that is passed
        let p = unsafe { libc::getcwd(buf.as_mut_ptr().cast(), buf.len()) };
        if p.is_null() {
            return Err(io::Error::last_os_error());
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        Ok(PathBuf::from(OsStr::from_bytes(&buf[..end])))
    }

    fn chdir(&self, path: &Path) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: `c` is a nul-terminated path
        check_int(unsafe { libc::chdir(c.as_ptr()) })
    }

    fn is_dir(&self, path: &Path) -> bool {
        let Ok(c) = cstr(path) else { return false };
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `c` is a nul-terminated path and `st` is a stat buffer
        let rc = unsafe { libc::stat(c.as_ptr(), st.as_mut_ptr()) };
        // SAFETY: `stat` filled the buffer when it returned 0
        rc == 0 && unsafe { st.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFDIR
    }

    fn exists(&self, path: &Path) -> bool {
        let Ok(c) = cstr(path) else { return false };
        // SAFETY: `c` is a nul-terminated path
        unsafe { libc::access(c.as_ptr(), libc::F_OK) == 0 }
    }

    fn make_private(&self) -> io::Result<()> {
        self.mount(
            None,
            Path::new("/"),
            None,
            libc::MS_REC | libc::MS_PRIVATE,
            "",
        )
    }

    fn seal(&self, target: &Path) -> io::Result<()> {
        // the one flag on this mount only (a remount of a mount in a new user namespace is refused with EACCES when
        // it must keep the locked flags of the new tmpfs)
        let c = cstr(target)?;
        let attr = MountAttr {
            attr_set: MOUNT_ATTR_RDONLY,
            attr_clr: 0,
            propagation: 0,
            userns_fd: 0,
        };
        // SAFETY: `attr` is a live struct of the size that is passed; `c` is a nul-terminated path
        check(unsafe {
            libc::syscall(
                SYS_MOUNT_SETATTR,
                libc::AT_FDCWD,
                c.as_ptr(),
                0 as libc::c_uint,
                &attr as *const MountAttr,
                std::mem::size_of::<MountAttr>(),
            )
        })
        .map(|_| ())
    }

    fn tmpfs(&self, target: &Path, options: &str, rdonly: bool) -> io::Result<()> {
        let flags = libc::MS_NOSUID | libc::MS_NODEV | if rdonly { libc::MS_RDONLY } else { 0 };
        self.mount(Some("tmpfs"), target, Some("tmpfs"), flags, options)
    }

    fn clone_tree(&self, source: &Path) -> io::Result<Detached> {
        let fd = self.open_tree(
            libc::AT_FDCWD,
            source,
            OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | AT_RECURSIVE,
        )?;
        Ok(Detached { fd, is_dir: true })
    }

    fn clone_entry(&self, tree: &Detached, rel: &Path) -> io::Result<Detached> {
        let fd = self.open_tree(
            tree.fd.as_raw_fd(),
            rel,
            OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | AT_RECURSIVE,
        )?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `fd` is open and `st` is a stat buffer; an empty path with AT_EMPTY_PATH stats the descriptor
        check_int(unsafe {
            libc::fstatat(
                fd.as_raw_fd(),
                c"".as_ptr(),
                st.as_mut_ptr(),
                libc::AT_EMPTY_PATH,
            )
        })?;
        // SAFETY: `fstatat` filled the buffer when it returned 0
        let is_dir = unsafe { st.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFDIR;
        self.set_rdonly(fd.as_raw_fd(), true)?;
        Ok(Detached { fd, is_dir })
    }

    fn attach(&self, d: &Detached, target: &Path) -> io::Result<()> {
        if !self.is_dir(target) {
            if let Some(parent) = target.parent() {
                self.mkdir_all(parent)?;
            }
            if d.is_dir {
                self.mkdir_all(target)?;
            } else {
                self.touch(target)?;
            }
        }
        let c = cstr(target)?;
        // SAFETY: the descriptor is open, both paths are nul-terminated and the empty one goes with F_EMPTY_PATH
        check(unsafe {
            libc::syscall(
                SYS_MOVE_MOUNT,
                d.fd.as_raw_fd(),
                c"".as_ptr(),
                libc::AT_FDCWD,
                c.as_ptr(),
                MOVE_MOUNT_F_EMPTY_PATH,
            )
        })
        .map(|_| ())
    }

    fn hide(&self, target: &Path) -> io::Result<()> {
        if self.is_dir(target) {
            return self.tmpfs(target, "size=4k,mode=0555", true);
        }
        let null = self.open_tree(
            libc::AT_FDCWD,
            Path::new("/dev/null"),
            OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC,
        )?;
        self.attach(
            &Detached {
                fd: null,
                is_dir: false,
            },
            target,
        )
    }

    fn caps(&self) -> io::Result<CapSets> {
        let mut head = CapHeader {
            version: CAP_V3,
            pid: 0,
        };
        let mut data = [CapData::default(); 2];
        // SAFETY: the header and the two data words are live structs of the layout that capget wants
        check(unsafe {
            libc::syscall(
                libc::SYS_capget,
                &mut head as *mut CapHeader,
                data.as_mut_ptr(),
            )
        })?;
        let mut bounding = 0u64;
        for cap in 0..64u64 {
            // SAFETY: prctl with PR_CAPBSET_READ takes one integer and returns 1, 0, or -1 (EINVAL past the last cap)
            let r = unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap as libc::c_ulong, 0, 0, 0) };
            if r < 0 {
                break;
            }
            if r == 1 {
                bounding |= 1 << cap;
            }
        }
        Ok(CapSets {
            effective: [data[0].effective, data[1].effective],
            permitted: [data[0].permitted, data[1].permitted],
            inheritable: [data[0].inheritable, data[1].inheritable],
            bounding,
        })
    }

    fn set_caps(&self, caps: &CapSets) -> io::Result<()> {
        // the new namespace gave a full bounding set; drop what the caller did not have (this needs the caps that the
        // namespace gave, so it comes before the capset that takes them away)
        for cap in 0..64u64 {
            // SAFETY: prctl with PR_CAPBSET_READ takes one integer and returns 1, 0, or -1 (EINVAL past the last cap)
            let r = unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap as libc::c_ulong, 0, 0, 0) };
            if r < 0 {
                break;
            }
            if r == 1 && caps.bounding & (1 << cap) == 0 {
                // SAFETY: prctl with PR_CAPBSET_DROP takes one capability number
                check_int(unsafe {
                    libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0)
                })?;
            }
        }
        let mut head = CapHeader {
            version: CAP_V3,
            pid: 0,
        };
        let data = [0, 1].map(|i| CapData {
            effective: caps.effective[i],
            permitted: caps.permitted[i],
            inheritable: caps.inheritable[i],
        });
        // SAFETY: as for capget
        check(unsafe {
            libc::syscall(libc::SYS_capset, &mut head as *mut CapHeader, data.as_ptr())
        })
        .map(|_| ())
    }

    fn cloexec_inherited(&self) -> io::Result<()> {
        // SAFETY: close_range takes three integers
        check(unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3,
                libc::c_uint::MAX,
                CLOSE_RANGE_CLOEXEC,
            )
        })
        .map(|_| ())
    }

    fn note(&self, line: &str) {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        // SAFETY: the buffer is as long as the length that is passed; a short or failed write of a note is no error
        unsafe { libc::write(2, bytes.as_ptr().cast(), bytes.len()) };
    }

    fn exec_fd(&self, program: &File, args: &[std::ffi::OsString]) -> io::Error {
        let argv: Vec<CString> = args
            .iter()
            .map(|a| CString::new(a.as_bytes()).unwrap_or_default())
            .collect();
        let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        unsafe extern "C" {
            static environ: *const *const libc::c_char;
        }
        // SAFETY: argv is a null-terminated array of live strings; `environ` is the process's own; the call returns
        // only on failure
        unsafe {
            libc::syscall(
                libc::SYS_execveat,
                program.as_raw_fd(),
                c"".as_ptr(),
                ptrs.as_ptr(),
                environ,
                libc::AT_EMPTY_PATH,
            );
        }
        io::Error::last_os_error()
    }
}
