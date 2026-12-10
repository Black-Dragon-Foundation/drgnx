//! NVML (NVIDIA's management library) as the telemetry's GPU reader (`docs/develop/sleipnir.md`, "Resource telemetry").
//!
//! The library is loaded at run time (`libnvidia-ml.so.1`, which the driver installs; nothing links against it), so a
//! runner without an NVIDIA driver, or a build for a platform that has none, has no reader and no GPU series: never an
//! error. The calls go through [`Api`], a table of the seven entry points, so a test hands the reader a table of its own
//! functions that answer with recorded readings.
//!
//! All the cards are read together ([`GpuReading`]): the busiest one's utilisation and temperature, the memory and the
//! power summed.

use super::telemetry::{GpuReader, GpuReading};
use std::ffi::{c_int, c_uint, c_void};

/// NVML's `nvmlReturn_t` success.
const SUCCESS: c_int = 0;
/// `NVML_TEMPERATURE_GPU`.
const TEMPERATURE_GPU: c_int = 0;
const MIB: f64 = 1_048_576.0;

/// A card's handle: an opaque token NVML gives out.
pub type Device = *mut c_void;

/// `nvmlUtilization_t`.
#[repr(C)]
#[derive(Default)]
pub struct Utilization {
    pub gpu: c_uint,
    pub memory: c_uint,
}

/// `nvmlMemory_t`.
#[repr(C)]
#[derive(Default)]
pub struct Memory {
    pub total: u64,
    pub free: u64,
    pub used: u64,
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
    /// `nvmlDeviceGetUtilizationRates`
    pub util: unsafe extern "C" fn(Device, *mut Utilization) -> c_int,
    /// `nvmlDeviceGetMemoryInfo`
    pub memory: unsafe extern "C" fn(Device, *mut Memory) -> c_int,
    /// `nvmlDeviceGetTemperature`
    pub temp: unsafe extern "C" fn(Device, c_int, *mut c_uint) -> c_int,
    /// `nvmlDeviceGetPowerUsage` (milliwatts)
    pub power: unsafe extern "C" fn(Device, *mut c_uint) -> c_int,
}

/// The reader: the cards NVML found at the start.
pub struct Nvml {
    api: Api,
    devices: Vec<Device>,
    /// Keeps the library mapped for as long as [`Api`]'s functions are called.
    _lib: Option<libloading::Library>,
}

// SAFETY: a `Device` is a token NVML hands out, never dereferenced here, and NVML's calls may come from any thread once
// it is initialised.
unsafe impl Send for Nvml {}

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
                util: *lib.get(b"nvmlDeviceGetUtilizationRates\0").ok()?,
                memory: *lib.get(b"nvmlDeviceGetMemoryInfo\0").ok()?,
                temp: *lib.get(b"nvmlDeviceGetTemperature\0").ok()?,
                power: *lib.get(b"nvmlDeviceGetPowerUsage\0").ok()?,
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
                devices,
                _lib: lib,
            })
        }
    }
}

impl GpuReader for Nvml {
    fn read(&mut self, _b: &saman::Blocking) -> Option<GpuReading> {
        let (mut util, mut used, mut total, mut temp, mut power) =
            (None::<f64>, 0.0, None::<f64>, None::<f64>, None::<f64>);
        for &d in &self.devices {
            // SAFETY: as in `with_api`: D came from NVML, the out pointers are to locals of this iteration.
            unsafe {
                let mut u = Utilization::default();
                if (self.api.util)(d, &mut u) == SUCCESS {
                    util = Some(util.map_or(f64::from(u.gpu), |x| x.max(f64::from(u.gpu))));
                }
                let mut m = Memory::default();
                if (self.api.memory)(d, &mut m) == SUCCESS {
                    used += m.used as f64 / MIB;
                    total = Some(total.unwrap_or(0.0) + m.total as f64 / MIB);
                }
                let mut t: c_uint = 0;
                if (self.api.temp)(d, TEMPERATURE_GPU, &mut t) == SUCCESS {
                    temp = Some(temp.map_or(f64::from(t), |x| x.max(f64::from(t))));
                }
                let mut p: c_uint = 0;
                if (self.api.power)(d, &mut p) == SUCCESS {
                    power = Some(power.unwrap_or(0.0) + f64::from(p) / 1000.0);
                }
            }
        }
        Some(GpuReading {
            util: util?,
            mem_mib: used,
            mem_total_mib: total,
            temp_c: temp,
            power_w: power,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // a recorded machine: two cards. A device handle is its index plus one.
    const UTIL: [c_uint; 2] = [30, 55];
    const USED_MIB: [u64; 2] = [1024, 3072];
    const TOTAL_MIB: [u64; 2] = [8192, 8192];
    const TEMP_C: [c_uint; 2] = [50, 66];
    const POWER_MW: [c_uint; 2] = [100_000, 150_500];

    fn at(d: Device) -> usize {
        d as usize - 1
    }

    unsafe extern "C" fn init_ok() -> c_int {
        0
    }
    unsafe extern "C" fn init_no_driver() -> c_int {
        9
    }
    unsafe extern "C" fn count_two(n: *mut c_uint) -> c_int {
        unsafe { *n = 2 };
        0
    }
    unsafe extern "C" fn count_none(n: *mut c_uint) -> c_int {
        unsafe { *n = 0 };
        0
    }
    unsafe extern "C" fn handle(i: c_uint, d: *mut Device) -> c_int {
        unsafe { *d = (i as usize + 1) as Device };
        0
    }
    unsafe extern "C" fn util(d: Device, u: *mut Utilization) -> c_int {
        unsafe {
            *u = Utilization {
                gpu: UTIL[at(d)],
                memory: 0,
            }
        };
        0
    }
    unsafe extern "C" fn memory(d: Device, m: *mut Memory) -> c_int {
        let (used, total) = (USED_MIB[at(d)] << 20, TOTAL_MIB[at(d)] << 20);
        unsafe {
            *m = Memory {
                total,
                free: total - used,
                used,
            }
        };
        0
    }
    unsafe extern "C" fn temp(d: Device, kind: c_int, t: *mut c_uint) -> c_int {
        assert_eq!(kind, 0, "the GPU's own sensor");
        unsafe { *t = TEMP_C[at(d)] };
        0
    }
    unsafe extern "C" fn power(d: Device, p: *mut c_uint) -> c_int {
        unsafe { *p = POWER_MW[at(d)] };
        0
    }
    unsafe extern "C" fn power_unsupported(_: Device, _: *mut c_uint) -> c_int {
        3
    }

    fn api() -> Api {
        Api {
            init: init_ok,
            count: count_two,
            handle,
            util,
            memory,
            temp,
            power,
        }
    }

    /// [D] pure (recorded readings behind the entry points): two cards read as one: the busiest one's utilisation and
    /// temperature, the memory and the power (milliwatts to watts) summed.
    #[test]
    fn two_cards_read_as_one_reading() {
        saman::entry(|b| {
            let mut n = Nvml::with_api(api(), None).expect("two cards");
            assert_eq!(
                n.read(b),
                Some(GpuReading {
                    util: 55.0,
                    mem_mib: 4096.0,
                    mem_total_mib: Some(16_384.0),
                    temp_c: Some(66.0),
                    power_w: Some(250.5),
                })
            );
        })
        .unwrap();
    }

    /// [D] pure: a card that can't say its power (`NVML_ERROR_NOT_SUPPORTED`) has no power series, and the rest is
    /// there.
    #[test]
    fn what_a_card_cannot_say_has_no_series() {
        saman::entry(|b| {
            let a = Api {
                power: power_unsupported,
                ..api()
            };
            let mut n = Nvml::with_api(a, None).expect("two cards");
            let r = n.read(b).expect("a reading");
            assert_eq!((r.util, r.power_w), (55.0, None));
            assert_eq!(r.temp_c, Some(66.0));
        })
        .unwrap();
    }

    /// [D] pure: a driver that does not start, or a machine with no card, is no reader.
    #[test]
    fn no_driver_or_no_card_is_no_reader() {
        let a = Api {
            init: init_no_driver,
            ..api()
        };
        assert!(Nvml::with_api(a, None).is_none());
        let a = Api {
            count: count_none,
            ..api()
        };
        assert!(Nvml::with_api(a, None).is_none());
    }

    /// [D] pure: a library that is not there, and one that is there without NVML's entry points (this process's own
    /// symbols), is no reader and no error.
    #[test]
    fn an_absent_library_is_no_reader() {
        assert!(Nvml::open("libdrgnx-no-such-nvml.so.9").is_none());
        #[cfg(unix)]
        {
            let me = libloading::os::unix::Library::this();
            assert!(Nvml::from_library(me.into()).is_none());
        }
    }
}
