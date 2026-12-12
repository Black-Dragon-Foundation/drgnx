//! NVML (NVIDIA's management library) read in this process: a card's free video memory and the processes that work on it.
//!
//! The hub looks at the device before each batch of documents, and each look was two `nvidia-smi` processes (a CPU peak
//! of about 250 % for the moment of each, the user, 2026-12-12). A look here is a few calls into the driver's library: it
//! stays fresh at every look and costs microseconds.
//!
//! The library is loaded at run time (`libnvidia-ml.so.1`, which the driver installs; nothing links against it), so a
//! machine without an NVIDIA driver has no reader: the same answer as a machine without `nvidia-smi`, never an error. The
//! calls go through [`Api`], a table of the entry points, so a test hands the reader a table of its own functions that
//! answer with recorded readings.
//!
//! This crate is the one owner of the dlopen of NVML: reading a device is not a process to run. Its unsafe code is the
//! calls into the driver's C functions, each with its reason. (The runner's telemetry reader, `sleipnir`, loads the same
//! library for its own readings; it moves here with the C25 step that follows lane 1's merge.)

use std::ffi::{c_char, c_int, c_uint, c_ulonglong, c_void};

/// NVML's `nvmlReturn_t` success.
const SUCCESS: c_int = 0;
/// `NVML_ERROR_INSUFFICIENT_SIZE`: the answer is longer than the buffer; the count says by how much.
const INSUFFICIENT_SIZE: c_int = 7;
const MIB: u64 = 1_048_576;

/// A card's handle: an opaque token NVML gives out.
pub type Device = *mut c_void;

/// `nvmlMemory_t`.
#[repr(C)]
#[derive(Default)]
pub struct Memory {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}

/// `nvmlProcessUtilizationSample_t`: one process's share of a card since an earlier time.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ProcessSample {
    pub pid: c_uint,
    pub time_stamp: c_ulonglong,
    pub sm_util: c_uint,
    pub mem_util: c_uint,
    pub enc_util: c_uint,
    pub dec_util: c_uint,
}

/// The entry points the reader calls, as NVML names them in its C header.
#[derive(Clone, Copy)]
pub struct Api {
    /// `nvmlInit_v2`
    pub init: unsafe extern "C" fn() -> c_int,
    /// `nvmlDeviceGetCount_v2`
    pub count: unsafe extern "C" fn(*mut c_uint) -> c_int,
    /// `nvmlDeviceGetHandleByIndex_v2`
    pub handle: unsafe extern "C" fn(c_uint, *mut Device) -> c_int,
    /// `nvmlDeviceGetMemoryInfo`
    pub memory: unsafe extern "C" fn(Device, *mut Memory) -> c_int,
    /// `nvmlDeviceGetProcessUtilization` (device, samples or null, count in and out, the time seen last)
    pub process_utilization:
        unsafe extern "C" fn(Device, *mut ProcessSample, *mut c_uint, c_ulonglong) -> c_int,
    /// `nvmlSystemGetProcessName` (pid, buffer, buffer length)
    pub process_name: unsafe extern "C" fn(c_uint, *mut c_char, c_uint) -> c_int,
}

/// A process that works on a card: what `nvidia-smi pmon` shows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Busy {
    pub pid: i32,
    pub name: String,
    /// Its share of the card's streaming multiprocessors since the last look, in percent.
    pub sm_percent: u32,
}

/// The reader: the cards NVML found at the start.
pub struct Nvml {
    api: Api,
    devices: Vec<Device>,
    /// Per card, the newest sample time a look has seen: the next look asks for what happened since.
    seen: std::sync::Mutex<Vec<u64>>,
    /// Keeps the library mapped for as long as [`Api`]'s functions are called.
    _lib: Option<libloading::Library>,
}

// SAFETY: a `Device` is a token NVML hands out, never dereferenced here, and NVML's calls may come from any thread once
// it is initialised.
unsafe impl Send for Nvml {}
// SAFETY: as above; the only state of the reader, the times seen, is behind a lock.
unsafe impl Sync for Nvml {}

impl Nvml {
    /// The driver's library (`libnvidia-ml.so.1`, or the unversioned name a developer install has), none when this
    /// machine has no NVIDIA driver or no card.
    pub fn load() -> Option<Nvml> {
        ["libnvidia-ml.so.1", "libnvidia-ml.so"]
            .into_iter()
            .find_map(Nvml::open)
    }

    /// The library NAME (a name `dlopen` finds, or a path), none when it is not there, lacks an entry point or finds no
    /// card.
    pub fn open(name: &str) -> Option<Nvml> {
        // SAFETY: loading NVML runs its initialisers, as any `dlopen` does.
        let lib = unsafe { libloading::Library::new(name) }.ok()?;
        Nvml::from_library(lib)
    }

    /// The reader over an opened LIB.
    pub fn from_library(lib: libloading::Library) -> Option<Nvml> {
        // SAFETY: each symbol is NVML's documented C function of that name, with the signature of its header.
        let api = unsafe {
            Api {
                init: *lib.get(b"nvmlInit_v2\0").ok()?,
                count: *lib.get(b"nvmlDeviceGetCount_v2\0").ok()?,
                handle: *lib.get(b"nvmlDeviceGetHandleByIndex_v2\0").ok()?,
                memory: *lib.get(b"nvmlDeviceGetMemoryInfo\0").ok()?,
                process_utilization: *lib.get(b"nvmlDeviceGetProcessUtilization\0").ok()?,
                process_name: *lib.get(b"nvmlSystemGetProcessName\0").ok()?,
            }
        };
        Nvml::with_api(api, Some(lib))
    }

    /// The reader over API (LIB keeps its library mapped): initialises NVML and finds the cards, none when it can't or
    /// there are none.
    pub fn with_api(api: Api, lib: Option<libloading::Library>) -> Option<Nvml> {
        // SAFETY: the entry points of NVML (or a test's stand-ins) with their documented signatures; the out
        // pointers are to locals that outlive each call.
        unsafe {
            if (api.init)() != SUCCESS {
                return None;
            }
            let mut n: c_uint = 0;
            if (api.count)(&mut n) != SUCCESS {
                return None;
            }
            let mut devices = Vec::new();
            for i in 0..n {
                let mut d: Device = std::ptr::null_mut();
                if (api.handle)(i, &mut d) == SUCCESS {
                    devices.push(d);
                }
            }
            if devices.is_empty() {
                return None;
            }
            Some(Nvml {
                api,
                seen: std::sync::Mutex::new(vec![0; devices.len()]),
                devices,
                _lib: lib,
            })
        }
    }

    /// Card INDEX's free video memory in MiB, none when NVML does not tell.
    pub fn free_mib(&self, index: usize) -> Option<u64> {
        let d = *self.devices.get(index)?;
        let mut m = Memory::default();
        // SAFETY: D came from NVML; the out pointer is to a local of this call.
        (unsafe { (self.api.memory)(d, &mut m) } == SUCCESS).then_some(m.free / MIB)
    }

    /// The processes that worked on card INDEX since the last look (the first look: since the library started
    /// counting), with their share of its multiprocessors: `nvidia-smi pmon`'s `sm` column, over the time between two
    /// looks. A card that no process used answers none.
    pub fn busy(&self, index: usize) -> Vec<Busy> {
        let Some(&d) = self.devices.get(index) else {
            return Vec::new();
        };
        let since = saman::lock(&self.seen)[index];
        let mut n: c_uint = 0;
        // SAFETY: D came from NVML; a null buffer with a count of 0 asks how many samples there are.
        let asked =
            unsafe { (self.api.process_utilization)(d, std::ptr::null_mut(), &mut n, since) };
        if n == 0 || (asked != SUCCESS && asked != INSUFFICIENT_SIZE) {
            return Vec::new();
        }
        let mut samples = vec![ProcessSample::default(); n as usize];
        // SAFETY: SAMPLES has room for N samples, as the count says; NVML sets N to the number it wrote.
        let got = unsafe { (self.api.process_utilization)(d, samples.as_mut_ptr(), &mut n, since) };
        if got != SUCCESS {
            return Vec::new();
        }
        samples.truncate(n as usize);
        if let Some(newest) = samples.iter().map(|s| s.time_stamp).max() {
            let mut s = saman::lock(&self.seen);
            s[index] = s[index].max(newest);
        }
        // one process may have several samples (a context each): its share is the sum, over its newest
        let mut by_pid: Vec<(u32, u32)> = Vec::new();
        for s in &samples {
            match by_pid.iter_mut().find(|(pid, _)| *pid == s.pid) {
                Some((_, sm)) => *sm += s.sm_util,
                None => by_pid.push((s.pid, s.sm_util)),
            }
        }
        by_pid
            .into_iter()
            .map(|(pid, sm)| Busy {
                pid: pid as i32,
                name: self.name_of(pid),
                sm_percent: sm,
            })
            .collect()
    }

    fn name_of(&self, pid: u32) -> String {
        let mut buf = [0 as c_char; 128];
        // SAFETY: BUF is as long as the length given; NVML writes a NUL-ended name into it.
        if unsafe { (self.api.process_name)(pid, buf.as_mut_ptr(), buf.len() as c_uint) } != SUCCESS
        {
            return "?".to_owned();
        }
        let bytes: Vec<u8> = buf
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        let full = String::from_utf8_lossy(&bytes).into_owned();
        // pmon shows the program's name, not its path
        full.rsplit('/').next().unwrap_or("?").to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn init() -> c_int {
        SUCCESS
    }
    unsafe extern "C" fn count(n: *mut c_uint) -> c_int {
        // SAFETY: the reader passes a local.
        unsafe { *n = 2 };
        SUCCESS
    }
    unsafe extern "C" fn handle(i: c_uint, d: *mut Device) -> c_int {
        // SAFETY: the reader passes a local.
        unsafe { *d = (i as usize + 1) as Device };
        SUCCESS
    }
    unsafe extern "C" fn memory(d: Device, m: *mut Memory) -> c_int {
        let free = if d as usize == 1 { 5532 } else { 812 };
        // SAFETY: the reader passes a local.
        unsafe {
            *m = Memory {
                total: 8192 * MIB,
                free: free * MIB,
                used: (8192 - free) * MIB,
            }
        };
        SUCCESS
    }
    /// Card 0 has three samples (two of one process); card 1 none. A look from `since` sees only newer samples.
    unsafe extern "C" fn utilization(
        d: Device,
        out: *mut ProcessSample,
        n: *mut c_uint,
        since: c_ulonglong,
    ) -> c_int {
        let all = [
            (4242, 100, 60),
            (4242, 101, 27),
            (900, 100, 2),
            (4242, 50, 99), // older than a look that has seen 100
        ];
        let mine: Vec<ProcessSample> = if d as usize == 2 {
            all.iter()
                .filter(|a| a.1 > since)
                .map(|&(pid, t, sm)| ProcessSample {
                    pid,
                    time_stamp: t,
                    sm_util: sm,
                    ..Default::default()
                })
                .collect()
        } else {
            Vec::new()
        };
        // SAFETY: the reader passes a count and, with a count to fill, a buffer of that size.
        unsafe {
            if out.is_null() {
                *n = mine.len() as c_uint;
                return INSUFFICIENT_SIZE;
            }
            for (i, s) in mine.iter().enumerate().take(*n as usize) {
                *out.add(i) = *s;
            }
            *n = mine.len().min(*n as usize) as c_uint;
        }
        SUCCESS
    }
    unsafe extern "C" fn name(pid: c_uint, buf: *mut c_char, len: c_uint) -> c_int {
        let text: &[u8] = match pid {
            4242 => b"/usr/bin/python3\0",
            900 => b"Xorg\0",
            _ => return 1,
        };
        assert!(text.len() <= len as usize);
        for (i, &c) in text.iter().enumerate() {
            // SAFETY: the reader's buffer holds LEN bytes and the text fits.
            unsafe { *buf.add(i) = c as c_char };
        }
        SUCCESS
    }

    fn reader() -> Nvml {
        Nvml::with_api(
            Api {
                init,
                count,
                handle,
                memory,
                process_utilization: utilization,
                process_name: name,
            },
            None,
        )
        .expect("a fake card")
    }

    /// The readings match what `nvidia-smi` printed: the free memory of each card in MiB, and a process's share summed over
    /// its samples with the program's name (not its path); a card of no process says none.
    #[test]
    fn the_readings_are_the_ones_nvidia_smi_gave() {
        let r = reader();
        assert_eq!(r.free_mib(0), Some(5532));
        assert_eq!(r.free_mib(1), Some(812));
        assert_eq!(r.free_mib(2), None, "no such card");
        assert!(r.busy(0).is_empty(), "card 0 had no process");
        let busy = r.busy(1);
        assert_eq!(
            busy,
            [
                Busy {
                    pid: 4242,
                    name: "python3".into(),
                    sm_percent: 60 + 27 + 99
                },
                Busy {
                    pid: 900,
                    name: "Xorg".into(),
                    sm_percent: 2
                },
            ]
        );
    }

    /// A look asks for what happened since the last one: the second look of a card sees no sample of the first.
    #[test]
    fn a_look_sees_only_what_is_new() {
        let r = reader();
        assert!(!r.busy(1).is_empty());
        assert!(r.busy(1).is_empty(), "the samples at 100 and 101 were seen");
    }
}
