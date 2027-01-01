//! What the harness asks of the system: which one it is, what the kernel says of a process and of the harness itself.

use stofn::proc::Command;

/// The harness runs on Linux.
pub const LINUX: bool = cfg!(target_os = "linux");
/// The harness runs on macOS.
pub const MACOS: bool = cfg!(target_os = "macos");

/// The folder where the kernel tells of its processes (a test has a stand-in).
pub const PROC: &str = "/proc";

/// The result of a step: an error is the text of the failure.
type R<T = ()> = Result<T, String>;

/// The kernel's `stat` line of process PID.
pub fn stat(b: &saman::Blocking, pid: u32) -> std::io::Result<String> {
    eitri::fs::read_sys_to_string(b, "/proc", format!("/proc/{pid}/stat"))
}

/// The kernel's file NAME of the harness itself (`status`, `attr/current`).
pub fn own(b: &saman::Blocking, name: &str) -> std::io::Result<String> {
    eitri::fs::read_sys_to_string(b, "/proc", format!("self/{name}"))
}

/// What the hub's threads are doing (state letter, kernel wait channel, name) and the machine's load, for a failure
/// that names a silent hub: an expect that sees nothing within its real time is either a hub that waits on something
/// or a machine too busy to run it, and these lines tell which.  Best effort: nothing where `/proc` is not there.
pub fn proc_waits(b: &saman::Blocking, pid: u32) -> String {
    let mut out = String::new();
    if let Ok(load) = eitri::fs::read_sys_to_string(b, "/proc", "/proc/loadavg") {
        out.push_str(&format!("load average: {}\n", load.trim()));
    }
    let read = |p: String| {
        eitri::fs::read_sys_to_string(b, "/proc", p)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let Ok(tasks) = eitri::fs::read_dir(b, format!("/proc/{pid}/task")) else {
        return out;
    };
    let mut rows: Vec<String> = tasks
        .flatten()
        .map(|t| {
            let dir = t.path();
            let stat = read(format!("{}/stat", dir.display()));
            let state = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.chars().next())
                .unwrap_or('?');
            format!(
                "  thread {} {} state {state} wchan {}",
                t.file_name().to_string_lossy(),
                read(format!("{}/comm", dir.display())),
                read(format!("{}/wchan", dir.display()))
            )
        })
        .collect();
    rows.sort();
    out.push_str(&rows.join("\n"));
    out
}

/// A process's argv (`environ` false) or the environment it started with, as the system shows them to the same
/// user: `/proc/PID/cmdline` and `/proc/PID/environ` on Linux, `sysctl kern.procargs2` on macOS (no `/proc` there).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn proc_strings(b2: &saman::Blocking, pid: u32, environ: bool) -> R<Vec<String>> {
    let path = format!(
        "/proc/{pid}/{}",
        if environ { "environ" } else { "cmdline" }
    );
    let bytes = eitri::fs::read(b2, &path).map_err(|e| format!("{path}: {e}"))?;
    Ok(bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

#[cfg(target_os = "macos")]
pub(crate) fn proc_strings(_b: &saman::Blocking, pid: u32, environ: bool) -> R<Vec<String>> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let argmax_ptr: *mut libc::c_int = &mut argmax;
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            argmax_ptr.cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(format!(
            "sysctl kern.argmax: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut buf =
        vec![0u8; usize::try_from(argmax).map_err(|_| format!("kern.argmax is {argmax}"))?];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(format!(
            "sysctl kern.procargs2 of pid {pid}: {}",
            std::io::Error::last_os_error()
        ));
    }
    buf.truncate(size);
    let (argv, env) = split_procargs2(&buf)?;
    Ok(if environ { env } else { argv })
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub(crate) fn proc_strings(_b: &saman::Blocking, _pid: u32, _environ: bool) -> R<Vec<String>> {
    Err("reading a process's argv or environment is not implemented on this system".into())
}

/// Is `/proc/PID/environ` refused (EACCES) to a process of the same user without `CAP_SYS_PTRACE`?  That is what a
/// non-dumpable process looks like from outside (`PR_SET_DUMPABLE 0`).  Where the harness has the capability (root on
/// a CI host), which sees through it, `cat` reads under `setpriv` without it, as `run`'s `drop_ptrace` does.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn environ_refused(b: &saman::Blocking, pid: u32) -> R {
    let path = format!("/proc/{pid}/environ");
    let read = if crate::scenario::ptrace_effective(b) {
        let out = Command::new("setpriv")
            .args([
                "--inh-caps=-sys_ptrace",
                "--bounding-set=-sys_ptrace",
                "--",
                "cat",
                &path,
            ])
            .output(b)
            .map_err(|e| format!("cannot run setpriv: {e}"))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            Ok(())
        } else if stderr.contains("Permission denied") {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        } else {
            Err(std::io::Error::other(stderr.trim().to_string()))
        }
    } else {
        eitri::fs::read(b, &path).map(drop)
    };
    match read {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
        Ok(()) => Err(format!(
            "{path} reads without CAP_SYS_PTRACE: pid {pid} is dumpable"
        )),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// macOS's protection is `PT_DENY_ATTACH`, which only an attach would show (and it signals the attacher): nothing is
/// checked here; a hub that could not deny it refuses keys and says so (`server::harden`).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn environ_refused(_b: &saman::Blocking, _pid: u32) -> R {
    Ok(())
}

/// `kern.procargs2`'s buffer: argc (a native-endian i32), the executable's path, NUL padding, argc arguments, then the
/// environment up to the first empty string.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn split_procargs2(buf: &[u8]) -> R<(Vec<String>, Vec<String>)> {
    let head: [u8; 4] = buf
        .get(..4)
        .and_then(|h| h.try_into().ok())
        .ok_or("kern.procargs2 is shorter than its argc")?;
    let argc = usize::try_from(i32::from_ne_bytes(head))
        .map_err(|_| "kern.procargs2 has a negative argc")?;
    let rest = &buf[4..];
    let rest = &rest[rest.iter().position(|&b| b == 0).unwrap_or(rest.len())..];
    let rest = &rest[rest.iter().position(|&b| b != 0).unwrap_or(rest.len())..];
    let mut pieces = rest
        .split(|&b| b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let argv: Vec<String> = pieces.by_ref().take(argc).collect();
    if argv.len() < argc {
        return Err(format!(
            "kern.procargs2 has {} of its {argc} arguments",
            argv.len()
        ));
    }
    Ok((argv, pieces.take_while(|s| !s.is_empty()).collect()))
}
