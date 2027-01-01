//! Which llama.cpp build and which GPUs the local engine runs on (MP-20, revised 2026-11-23: "use ROCm for AMD, CUDA for
//! NVIDIA").
//!
//! Two steps, both pure over values a test states:
//!
//! 1. [`vendor_picks`]: from the machine's GPUs (what sysfs and `nvidia-smi` say, [`Machine::read`]) and the visible-device
//!    variables, the pinned asset of each vendor: CUDA for NVIDIA (the newest build the driver runs), ROCm for AMD on
//!    x64 when `/dev/kfd` is there and the card's gfx target is on [`ROCM_TARGETS`], Metal on macOS, Vulkan for Intel
//!    and for any GPU the vendor build cannot drive (the reason is kept, `doctor` names it). This decides what is
//!    downloaded, before any engine runs.
//! 2. [`plan`]: from the devices each installed engine lists (`--list-devices`, [`parse_devices`]) and the user's
//!    settings, the engines to run: the fastest GPU by default, more when the user said so, none silently on the CPU.
//!    A machine with no usable GPU waits for the user's choice ([`NoGpu`]); it never indexes on the CPU unasked.

use hrafn_embed::{EngineAsset, engine_for, engine_of};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// The AMD gfx targets the ROCm build of the pinned release carries device code for. Source: the code objects
/// (`amdgcn-amd-amdhsa--gfxNNNN`) inside `libggml-hip.so` of `llama-b12200-bin-ubuntu-rocm-10.0-x64.tar.gz`, read with
/// `strings` on the desktop (2026-11-24; `gfx1250` appears in the file as text only, with no code object). The asset
/// bundles no rocBLAS or HIP runtime: those come from the system's ROCm, so a card may still be refused by its own
/// libraries (`doctor` runs `--list-devices` to see). A card outside the list runs on Vulkan, with the reason.
pub const ROCM_TARGETS: &[&str] = &[
    "gfx908", "gfx90a", "gfx942", "gfx950", "gfx1010", "gfx1011", "gfx1012", "gfx1030", "gfx1031",
    "gfx1032", "gfx1033", "gfx1034", "gfx1035", "gfx1036", "gfx1100", "gfx1101", "gfx1102",
    "gfx1103", "gfx1150", "gfx1151", "gfx1152", "gfx1200", "gfx1201",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Apple,
    Other,
}

impl Vendor {
    pub fn name(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
            Vendor::Apple => "Apple",
            Vendor::Other => "other",
        }
    }

    /// The vendor a device name (`NVIDIA GeForce RTX 4090`, `AMD Radeon RX 7900 XTX`) belongs to.
    pub fn of_name(name: &str) -> Vendor {
        let l = name.to_ascii_lowercase();
        let has = |keys: &[&str]| keys.iter().any(|k| l.contains(k));
        if has(&["nvidia", "geforce", "rtx", "quadro", "tesla", "gb10"]) {
            Vendor::Nvidia
        } else if has(&["amd", "radeon", "ryzen", "instinct"]) {
            Vendor::Amd
        } else if has(&["intel", "arc ", "iris", "uhd"]) {
            Vendor::Intel
        } else if has(&["apple"]) {
            Vendor::Apple
        } else {
            Vendor::Other
        }
    }
}

/// One GPU the host has, before any engine runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostGpu {
    pub vendor: Vendor,
    pub name: String,
    pub vram_mib: Option<u64>,
    pub integrated: bool,
    /// An AMD card's gfx target (`gfx1100`), when `/dev/kfd` names it.
    pub gfx: Option<String>,
}

/// What the machine offers.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    pub os: String,
    pub arch: String,
    pub gpus: Vec<HostGpu>,
    /// The NVIDIA driver's major version (`580`), when `nvidia-smi` says.
    pub nvidia_driver: Option<u32>,
    /// `nvidia-smi` ran but failed: the first line it printed (`Failed to initialize NVML: Driver/library version
    /// mismatch`). None when it answered, or when there is no `nvidia-smi` at all.
    pub nvidia_error: Option<String>,
    /// `/dev/kfd` exists.
    pub kfd: bool,
}

/// The variables that say which GPUs a program may use: NVIDIA's, then the two of AMD.
pub const VISIBLE_VARS: [&str; 3] = [
    "CUDA_VISIBLE_DEVICES",
    "ROCR_VISIBLE_DEVICES",
    "HIP_VISIBLE_DEVICES",
];

/// [`VISIBLE_VARS`] as the environment has them.
#[derive(Clone, Debug, Default)]
pub struct Visible {
    pub cuda: Option<String>,
    pub rocr: Option<String>,
    pub hip: Option<String>,
}

impl Visible {
    pub fn from_env() -> Visible {
        let [cuda, rocr, hip] = VISIBLE_VARS.map(stig::var);
        Visible { cuda, rocr, hip }
    }
}

/// The indices of N devices a visible-devices value SPEC leaves: unset keeps all, an empty value or one starting with
/// `-1` keeps none, a list of numbers keeps those (an id that is no number, a UUID, cannot be told apart here and keeps
/// all: the engine applies it itself).
pub fn visible(spec: Option<&str>, n: usize) -> Vec<usize> {
    let Some(spec) = spec else {
        return (0..n).collect();
    };
    let mut keep = Vec::new();
    for tok in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        match tok.parse::<i64>() {
            Ok(i) if i < 0 => break,
            Ok(i) if (i as usize) < n && !keep.contains(&(i as usize)) => keep.push(i as usize),
            Ok(_) => {}
            Err(_) => return (0..n).collect(),
        }
    }
    keep
}

/// The assets one vendor's GPUs run on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VendorPick {
    pub vendor: Vendor,
    /// How many of the vendor's GPUs are visible.
    pub gpus: usize,
    pub asset: &'static EngineAsset,
    /// Why this is the portable build and not the vendor's own (none when it is the vendor's).
    pub fallback: Option<String>,
    /// The vendor's build is the right one but cannot run now, and why (a driver that does not answer): the plan waits
    /// for it rather than run a slower build.
    pub wait: Option<String>,
    /// The best of the vendor's GPUs by [`speed_rank`].
    pub best: (bool, u64),
}

/// A rough speed order before anything is measured: a discrete GPU over an integrated one, then more memory.
pub fn speed_rank(g: &HostGpu) -> (bool, u64) {
    (!g.integrated, g.vram_mib.unwrap_or(0))
}

/// The gfx name of a `gfx_target_version` (`110000` is `gfx1100`, `90010` is `gfx90a`).
pub fn gfx_name(version: u64) -> String {
    format!(
        "gfx{}{}{:x}",
        version / 10000,
        (version / 100) % 100,
        version % 100
    )
}

/// The GPU the engine is planned on from what the machine offers alone (no process asked): the best visible GPU of the
/// best vendor, with the build it runs on. This is the reading `doctor`'s `vendors` rows come from ([`vendor_picks`]); the
/// engine's own `--list-devices` answer, which `doctor`'s `plan` has, can differ (a driver that does not answer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedGpu {
    pub name: String,
    /// The engine build's id (`EngineAsset::id`).
    pub asset: String,
    /// Why it is the portable build and not the vendor's own ([`VendorPick::fallback`]).
    pub fallback: Option<String>,
    /// Why the vendor's build cannot run now ([`VendorPick::wait`]).
    pub wait: Option<String>,
}

/// The planned GPU of MACHINE: none when no GPU is visible (the engine then runs on the CPU only by the user's choice,
/// which this reading does not look at).
pub fn planned_gpu(m: &Machine, vis: &Visible) -> Option<PlannedGpu> {
    let pick = vendor_picks(m, vis).into_iter().next()?;
    let gpu = m
        .gpus
        .iter()
        .filter(|g| g.vendor == pick.vendor)
        .max_by_key(|g| speed_rank(g))?;
    Some(PlannedGpu {
        name: gpu.name.clone(),
        asset: pick.asset.id(),
        fallback: pick.fallback,
        wait: pick.wait,
    })
}

/// What `status.embedder` says before any worker is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedderPlan {
    /// No engine runs here, and why (no GPU, and the CPU is not chosen).
    None { why: String },
    /// The engine would run and cannot yet, and why (not installed, a driver that does not answer).
    Waiting { why: String },
    /// The engine runs on this device, a GPU of the machine or (by the user's choice) the CPU.
    Planned {
        kind: &'static str,
        name: String,
        why: String,
    },
}

/// The plan of the embedder from what decides it: PLANNED the GPU the machine offers ([`planned_gpu`]), NO_GPU the user's
/// choice for a machine without one, INSTALLED the engine's install row (it exists after the consent and the download).
/// The parts of `doctor`'s resolve that decide a wait, without its `--list-devices` processes.
pub fn embedder_plan(planned: Option<&PlannedGpu>, no_gpu: NoGpu, installed: bool) -> EmbedderPlan {
    let Some(p) = planned else {
        return match no_gpu {
            NoGpu::Ask => EmbedderPlan::None {
                why: "no GPU is visible: the indexer waits until you choose what to do (search.no-gpu; `drgnx doctor` lists the options)".into(),
            },
            NoGpu::Pack => EmbedderPlan::None {
                why: "no local engine by your choice (search.no-gpu is pack): a pack or a remote GPU supplies the vectors".into(),
            },
            NoGpu::Cpu | NoGpu::CpuIdle if !installed => EmbedderPlan::Waiting {
                why: "the CPU engine is not installed".into(),
            },
            NoGpu::Cpu | NoGpu::CpuIdle => EmbedderPlan::Planned {
                kind: "cpu",
                name: "CPU".into(),
                why: "no GPU is visible: the CPU engine by your choice (search.no-gpu)".into(),
            },
        };
    };
    if let Some(why) = &p.wait {
        return EmbedderPlan::Waiting { why: why.clone() };
    }
    if !installed {
        return EmbedderPlan::Waiting {
            why: format!(
                "the engine ({}) is not installed: the download needs your consent",
                p.asset
            ),
        };
    }
    let mut why = format!("the engine's build {}", p.asset);
    if let Some(f) = &p.fallback {
        why.push_str("; ");
        why.push_str(f);
    }
    EmbedderPlan::Planned {
        kind: "gpu",
        name: p.name.clone(),
        why,
    }
}

/// The vendors of MACHINE's visible GPUs with their assets, the best vendor first.
pub fn vendor_picks(m: &Machine, vis: &Visible) -> Vec<VendorPick> {
    let mut picks = Vec::new();
    for vendor in [
        Vendor::Nvidia,
        Vendor::Amd,
        Vendor::Intel,
        Vendor::Apple,
        Vendor::Other,
    ] {
        let all: Vec<&HostGpu> = m.gpus.iter().filter(|g| g.vendor == vendor).collect();
        let keep: Vec<usize> = match vendor {
            Vendor::Nvidia => visible(vis.cuda.as_deref(), all.len()),
            Vendor::Amd => {
                let rocr = visible(vis.rocr.as_deref(), all.len());
                visible(vis.hip.as_deref(), rocr.len())
                    .into_iter()
                    .map(|p| rocr[p])
                    .collect()
            }
            _ => (0..all.len()).collect(),
        };
        let mine: Vec<&HostGpu> = keep.into_iter().map(|i| all[i]).collect();
        let Some(best) = mine.iter().map(|g| speed_rank(g)).max() else {
            continue;
        };
        let portable = engine_for(&m.os, &m.arch);
        let ((asset, fallback), wait) = match vendor {
            Vendor::Apple => ((engine_of(&m.os, &m.arch, "metal", 0), None), None),
            Vendor::Nvidia => match nvidia_waits(m) {
                Some((asset, why)) => ((asset, None), Some(why)),
                None => (nvidia_asset(m), None),
            },
            Vendor::Amd => (amd_asset(m, &mine), None),
            _ => ((portable, None), None),
        };
        let Some(asset) = asset.or(portable) else {
            continue;
        };
        picks.push(VendorPick {
            vendor,
            gpus: mine.len(),
            asset,
            fallback,
            wait,
            best,
        });
    }
    picks.sort_by_key(|p| std::cmp::Reverse(p.best));
    picks
}

/// An NVIDIA driver that is there but does not answer (`nvidia-smi` runs and fails: most often a driver updated without
/// a reboot): the CUDA build is still the one to run, so the plan waits for it (the newest CUDA build of the machine)
/// rather than drop to Vulkan.
fn nvidia_waits(m: &Machine) -> Option<(Option<&'static EngineAsset>, String)> {
    let failed = m.nvidia_error.as_deref()?;
    if m.os != "linux" || m.nvidia_driver.is_some() {
        return None;
    }
    let cuda = engine_of(&m.os, &m.arch, "cuda", u32::MAX)?;
    Some((
        Some(cuda),
        format!(
            "the NVIDIA driver does not answer (nvidia-smi: {failed}): after a driver update, reboot"
        ),
    ))
}

fn nvidia_asset(m: &Machine) -> (Option<&'static EngineAsset>, Option<String>) {
    let vulkan = |why: String| (engine_for(&m.os, &m.arch), Some(why));
    if m.os != "linux" {
        return vulkan(format!("drgnx pins no CUDA build for {}", m.os));
    }
    let Some(driver) = m.nvidia_driver else {
        return vulkan("no NVIDIA driver answers (nvidia-smi): the CUDA build needs one".into());
    };
    match engine_of(&m.os, &m.arch, "cuda", driver) {
        Some(a) => (Some(a), None),
        None => {
            let floor = hrafn_embed::engines_for(&m.os, &m.arch)
                .filter(|a| a.backend == "cuda")
                .map(|a| a.min_driver)
                .min();
            match floor {
                Some(f) => vulkan(format!(
                    "the NVIDIA driver {driver} is too old for the CUDA build (it needs {f} or newer): update the driver"
                )),
                None => vulkan(format!("drgnx pins no CUDA build for linux {}", m.arch)),
            }
        }
    }
}

fn amd_asset(m: &Machine, gpus: &[&HostGpu]) -> (Option<&'static EngineAsset>, Option<String>) {
    let vulkan = |why: String| (engine_for(&m.os, &m.arch), Some(why));
    if m.os != "linux" || m.arch != "x86_64" {
        return vulkan(format!("drgnx pins no ROCm build for {} {}", m.os, m.arch));
    }
    if !m.kfd {
        return vulkan("there is no /dev/kfd (the ROCm driver's compute node)".into());
    }
    let best = gpus.iter().max_by_key(|g| speed_rank(g));
    match best.and_then(|g| g.gfx.as_deref().map(|x| (x, g))) {
        Some((gfx, _)) if ROCM_TARGETS.contains(&gfx) => {
            (engine_of(&m.os, &m.arch, "rocm", 0), None)
        }
        Some((gfx, _)) => vulkan(format!(
            "{gfx} is not a target of the ROCm build ({}): it runs on Vulkan",
            ROCM_TARGETS.join(", ")
        )),
        None => vulkan("ROCm does not name the card (no gfx target in /sys/class/kfd)".into()),
    }
}

impl Machine {
    /// This machine: the GPUs sysfs lists (vendor ids), their memory, `nvidia-smi` for NVIDIA, `/sys/class/kfd` for the
    /// AMD cards' gfx targets.
    pub fn read(b: &saman::Blocking) -> Machine {
        Machine::read_from(b, Path::new(crate::platform::SYS))
    }

    /// This machine for the hub: [`Machine::read`], and with `test-hooks` the machine the tree `DRGNX_TEST_SYS` names
    /// describes ([`Machine::read_in`]), so a test hub never depends on the build machine's GPUs.
    pub fn read_here(b: &saman::Blocking) -> Machine {
        #[cfg(feature = "test-hooks")]
        if let Some(r) = stig::var_os("DRGNX_TEST_SYS") {
            return Machine::read_in(b, Path::new(&r));
        }
        Machine::read(b)
    }

    /// [`Machine::read`] with SYS as the sysfs root (a test's stand-in tree).
    pub fn read_from(b2: &saman::Blocking, sys: &Path) -> Machine {
        Machine::read_with(b2, sys, true)
    }

    /// The machine SYS describes alone: `nvidia-smi` is not run and `/dev/kfd` is not looked at, so the answer is the
    /// tree's whatever the host has (a conformance hub's fixture machine, `DRGNX_TEST_SYS`).
    pub fn read_in(b2: &saman::Blocking, sys: &Path) -> Machine {
        Machine::read_with(b2, sys, false)
    }

    fn read_with(b2: &saman::Blocking, sys: &Path, host: bool) -> Machine {
        let mut m = Machine {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            kfd: host && eitri::fs::present(b2, Path::new("/dev/kfd")),
            ..Machine::default()
        };
        if host && m.os == "macos" {
            m.gpus.push(HostGpu {
                vendor: Vendor::Apple,
                name: "Apple GPU".into(),
                vram_mib: None,
                integrated: false,
                gfx: None,
            });
            return m;
        }
        let mut cards: Vec<_> = eitri::fs::read_dir(b2, sys.join("class/drm"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.strip_prefix("card")
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(|e| e.path())
            .collect();
        cards.sort();
        // `class/drm/cardN` and its `device` are links the kernel owns
        let read = |p: &Path| {
            eitri::fs::read_sys_to_string(b2, sys, p)
                .ok()
                .map(|s| s.trim().to_owned())
        };
        let (smi, smi_error) = if host {
            nvidia_smi(b2)
        } else {
            (Vec::new(), None)
        };
        m.nvidia_driver = smi.first().and_then(|r| r.driver);
        m.nvidia_error = smi_error;
        let (mut nv, mut amd) = (0, 0);
        let gfx = kfd_gfx(b2, sys);
        for c in cards {
            let id = read(&c.join("device/vendor")).unwrap_or_default();
            let vram = read(&c.join("device/mem_info_vram_total"))
                .and_then(|s| s.parse::<u64>().ok())
                .map(|b| b / (1 << 20));
            match id.as_str() {
                "0x10de" => {
                    let row = smi.get(nv);
                    nv += 1;
                    m.gpus.push(HostGpu {
                        vendor: Vendor::Nvidia,
                        name: row.map_or_else(|| "NVIDIA GPU".into(), |r| r.name.clone()),
                        vram_mib: row.and_then(|r| r.vram_mib),
                        integrated: false,
                        gfx: None,
                    });
                }
                "0x1002" => {
                    let g = gfx.get(amd).cloned();
                    amd += 1;
                    m.gpus.push(HostGpu {
                        vendor: Vendor::Amd,
                        name: "AMD GPU".into(),
                        vram_mib: vram,
                        // an APU's carve-out is small
                        integrated: vram.is_some_and(|v| v < 2048),
                        gfx: g,
                    });
                }
                "0x8086" => m.gpus.push(HostGpu {
                    vendor: Vendor::Intel,
                    name: "Intel GPU".into(),
                    vram_mib: vram,
                    integrated: vram.is_none(),
                    gfx: None,
                }),
                _ => {}
            }
        }
        m
    }
}

struct SmiRow {
    name: String,
    vram_mib: Option<u64>,
    driver: Option<u32>,
}

/// `nvidia-smi`'s rows, and its failure when it ran but did not answer ([`smi_failure`]); no rows and no failure when
/// there is no `nvidia-smi`.
fn nvidia_smi(b: &saman::Blocking) -> (Vec<SmiRow>, Option<String>) {
    let out = crate::proc::Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.total,driver_version",
            "--format=csv,noheader,nounits",
        ])
        .stdin(std::process::Stdio::null())
        .output(b);
    let Ok(out) = out else {
        return (Vec::new(), None);
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let failed = smi_failure(
        out.status.success(),
        &stdout,
        &String::from_utf8_lossy(&out.stderr),
    );
    let rows = stdout
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            (f.len() == 3).then(|| SmiRow {
                name: f[0].to_owned(),
                vram_mib: f[1].parse().ok(),
                driver: f[2].split('.').next().and_then(|d| d.parse().ok()),
            })
        })
        .collect();
    (rows, failed)
}

/// The compute capability (`8.9` as `(8, 9)`) of each NVIDIA card, in `nvidia-smi` order, none for a card whose row does not
/// parse (so the rows keep their places); empty when `nvidia-smi` is missing or too old to say (TEI's support table needs it,
/// [`super::tei_support`]).
pub fn nvidia_compute_caps(b2: &saman::Blocking) -> Vec<Option<(u32, u32)>> {
    let out = crate::proc::Command::new("nvidia-smi")
        .args(["--query-gpu=compute_cap", "--format=csv,noheader,nounits"])
        .stdin(std::process::Stdio::null())
        .output(b2);
    let Ok(out) = out else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            let (a, b) = l.trim().split_once('.')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .collect()
}

/// The gfx name of each GPU node of `/sys/class/kfd/kfd/topology/nodes`, in node order (a CPU node says 0).
fn kfd_gfx(b: &saman::Blocking, sys: &Path) -> Vec<String> {
    let mut nodes: Vec<_> = eitri::fs::read_dir(b, sys.join("class/kfd/kfd/topology/nodes"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    nodes.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.parse::<u32>().ok())
    });
    nodes
        .iter()
        .filter_map(|n| eitri::fs::read_sys_to_string(b, sys, n.join("properties")).ok())
        .filter_map(|props| {
            props.lines().find_map(|l| {
                l.strip_prefix("gfx_target_version ")
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        })
        .filter(|&v| v > 0)
        .map(gfx_name)
        .collect()
}

/// One device an engine lists (`--list-devices`).
#[derive(Clone, Debug, PartialEq)]
pub struct EngineDevice {
    /// What `--device` takes: `ROCm0`, `CUDA1`, `Vulkan0`, `MTL0`.
    pub id: String,
    pub name: String,
    pub total_mib: u64,
    pub free_mib: Option<u64>,
}

impl EngineDevice {
    pub fn vendor(&self) -> Vendor {
        Vendor::of_name(&self.name)
    }

    /// A software rasteriser is no GPU.
    pub fn software(&self) -> bool {
        let l = self.name.to_ascii_lowercase();
        ["llvmpipe", "lavapipe", "swiftshader", "software"]
            .iter()
            .any(|s| l.contains(s))
    }

    /// An integrated GPU, by what its name says (`Ryzen`, `Radeon Graphics`, Intel's UHD and Iris, not Arc).
    pub fn integrated(&self) -> bool {
        let l = self.name.to_ascii_lowercase();
        if l.contains("arc ") || l.contains("arc(") {
            return false;
        }
        [
            "ryzen",
            "radeon graphics",
            "intel(r)",
            "uhd",
            "iris",
            "integrated",
        ]
        .iter()
        .any(|s| l.contains(s))
    }

    /// Its rank before anything is measured.
    pub fn rank(&self) -> (bool, u64) {
        (!self.integrated(), self.total_mib)
    }
}

/// The GPU devices in the text of `llama-server --list-devices`:
/// `  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 22212 MiB free)` or `  Vulkan0: ... (RADV NAVI31) (24560 MiB)`.
/// The `CPU` line is no GPU and is left out.
pub fn parse_devices(text: &str) -> Vec<EngineDevice> {
    text.lines()
        .filter_map(|l| {
            let (id, rest) = l.trim().split_once(": ")?;
            let name_part = id.trim_end_matches(|c: char| c.is_ascii_digit());
            if id == name_part
                || name_part == "CPU"
                || !id.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return None;
            }
            let (name, mem) = rest.trim_end().strip_suffix(')')?.rsplit_once(" (")?;
            let mut nums = mem.split(',').map(|p| {
                p.split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
            });
            let total = nums.next()??;
            let free = nums.next().flatten();
            Some(EngineDevice {
                id: id.to_owned(),
                name: name.trim().to_owned(),
                total_mib: total,
                free_mib: free,
            })
        })
        .collect()
}

/// `search.gpus`: which of the usable GPUs the engine pool uses.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum GpuSet {
    /// The fastest one (the default; the user is asked once whether to add the others).
    #[default]
    Fastest,
    All,
    /// The fastest N.
    Count(usize),
    /// These devices by id (`CUDA0`, `ROCm1`).
    Ids(Vec<String>),
}

/// `all`, `top:N` or `ids:ROCm0,CUDA1`; unset is the fastest only.
pub fn parse_gpu_set(v: Option<&str>) -> villa::Result<GpuSet> {
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(GpuSet::Fastest);
    };
    if v == "all" {
        return Ok(GpuSet::All);
    }
    if let Some(n) = v.strip_prefix("top:") {
        return n
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .map(GpuSet::Count)
            .ok_or_else(|| {
                villa::Error::invalid(format!(
                    "search.gpus: top:N needs a number over 0, not {n:?}"
                ))
            });
    }
    if let Some(ids) = v.strip_prefix("ids:") {
        let ids: Vec<String> = ids
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if !ids.is_empty() {
            return Ok(GpuSet::Ids(ids));
        }
    }
    Err(villa::Error::invalid(format!(
        "search.gpus: {v:?} is none of \"all\", \"top:N\", \"ids:DEVICE,DEVICE\""
    )))
}

/// `search.battery-gpu`: what the engine does on battery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BatteryGpu {
    /// Bulk indexing waits for AC.
    Pause,
    /// Only the integrated GPU runs.
    Integrated,
    /// The chosen GPUs run as on AC (the default).
    #[default]
    Discrete,
}

pub fn parse_battery_gpu(v: Option<&str>) -> villa::Result<BatteryGpu> {
    match v.map(str::trim).filter(|v| !v.is_empty()) {
        Some("pause") => Ok(BatteryGpu::Pause),
        Some("igpu") => Ok(BatteryGpu::Integrated),
        None | Some("dgpu") => Ok(BatteryGpu::Discrete),
        Some(o) => Err(villa::Error::invalid(format!(
            "search.battery-gpu: {o:?} is none of \"pause\", \"igpu\", \"dgpu\""
        ))),
    }
}

/// `search.no-gpu`: what a machine with no usable GPU does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NoGpu {
    /// Not chosen yet: bulk indexing waits and `doctor` offers the options.
    #[default]
    Ask,
    /// Index on the CPU, within the CPU limit.
    Cpu,
    /// Index on the CPU only while the machine is idle.
    CpuIdle,
    /// No local engine: a pack or a remote GPU supplies the vectors.
    Pack,
}

pub fn parse_no_gpu(v: Option<&str>) -> villa::Result<NoGpu> {
    match v.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(NoGpu::Ask),
        Some("cpu") => Ok(NoGpu::Cpu),
        Some("cpu-idle") => Ok(NoGpu::CpuIdle),
        Some("pack") => Ok(NoGpu::Pack),
        Some(o) => Err(villa::Error::invalid(format!(
            "search.no-gpu: {o:?} is none of \"cpu\", \"cpu-idle\", \"pack\""
        ))),
    }
}

/// The user's choices that decide the engines.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub gpus: GpuSet,
    pub battery: BatteryGpu,
    pub no_gpu: NoGpu,
}

/// The measured rates of the devices, vectors per second, by device id; kept with the pin.
pub type Rates = BTreeMap<String, f64>;

/// One engine of the pool: a device of an installed asset.
#[derive(Clone, Debug)]
pub struct Member {
    pub asset: &'static EngineAsset,
    pub device: EngineDevice,
}

/// Why a plan waits, as the engine's owner decides on it (`engine_owner`): what ends the wait, and whether it may be
/// looked at again with no event. The plan's `why` is the words; this is the type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCause {
    /// An installed engine did not list its devices (a driver that was busy, a build that does not answer).
    Listing,
    /// The vendor's driver does not answer (`nvidia-smi` fails: after an update, a reload or a reboot).
    Vendor,
    /// On battery, with `search.battery-gpu` at `pause`: bulk work waits for AC.
    OnBattery,
    /// The engine the plan needs is not installed.
    AssetMissing,
    /// No usable GPU, and the user has not chosen what to do (`search.no-gpu`).
    NoGpuChoice,
    /// No usable GPU, and the user chose a pack or a remote GPU.
    PackOnly,
}

/// What a battery plan says to a bulk caller in `search.battery-gpu = pause`: the engine runs for a question
/// as on AC, and bulk work (tier 2, history, any background embed) waits for AC.
pub const BATTERY_BULK_WHY: &str = "on battery: bulk indexing waits for AC (a question still uses the engine; search.battery-gpu: \"igpu\" or \"dgpu\" runs bulk work on battery)";

/// Whether the plan for a QUESTION is made as on battery (decision 6: a question on battery in `pause` mode plans as on
/// AC, so it can use the engine's fastest GPU; `igpu` and `dgpu` plan by their own rule on battery).
pub fn question_on_battery(cfg: &Config, on_battery: bool) -> bool {
    on_battery && cfg.battery != BatteryGpu::Pause
}

/// Whether a move of the power (AC to battery, or back) moves the plan: in `igpu` mode only. In `pause` mode it moves the
/// bulk hold ([`bulk_hold`]), and in `dgpu` mode the plan on battery is the plan on AC.
pub fn power_moves_plan(cfg: &Config) -> bool {
    cfg.battery == BatteryGpu::Integrated
}

/// Why bulk work waits while the host is on battery, in `pause` mode; none in `igpu` and `dgpu` mode, where the plan itself
/// picks the device bulk work runs on.
pub fn bulk_hold(cfg: &Config) -> Option<&'static str> {
    (cfg.battery == BatteryGpu::Pause).then_some(BATTERY_BULK_WHY)
}

/// What the hub runs.
#[derive(Clone, Debug)]
pub enum Plan {
    /// One engine per member, each `--device ID --split-mode none`.
    Gpu {
        members: Vec<Member>,
        /// Usable GPUs beyond the members, when the user was not asked yet (the card's question).
        ask_more: Vec<EngineDevice>,
        notes: Vec<String>,
    },
    /// The CPU engine, by the user's choice.
    Cpu {
        asset: &'static EngineAsset,
        idle_only: bool,
        notes: Vec<String>,
    },
    /// Nothing runs: bulk indexing waits, and why. NOTES are what the plan saw on the way (a vendor on Vulkan, and
    /// why).
    Wait {
        why: String,
        /// The type of WHY.
        cause: WaitCause,
        options: Vec<String>,
        notes: Vec<String>,
    },
}

impl Plan {
    /// The doctor's JSON section.
    pub fn json(&self) -> Value {
        match self {
            Plan::Gpu {
                members,
                ask_more,
                notes,
            } => json!({
                "mode": "gpu",
                "members": members.iter().map(|m| json!({
                    "asset": m.asset.id(), "device": m.device.id, "name": m.device.name,
                    "vram_mib": m.device.total_mib,
                })).collect::<Vec<_>>(),
                "ask_more": ask_more.iter().map(|d| format!("{}: {}", d.id, d.name)).collect::<Vec<_>>(),
                "notes": notes,
            }),
            Plan::Cpu {
                asset,
                idle_only,
                notes,
            } => json!({
                "mode": if *idle_only { "cpu-idle" } else { "cpu" },
                "asset": asset.id(), "notes": notes,
            }),
            Plan::Wait {
                why,
                options,
                notes,
                ..
            } => json!({"mode": "wait", "why": why, "options": options, "notes": notes}),
        }
    }

    /// A waiting plan's reason as the status says it, with its notes; none when the plan runs.
    pub fn wait_text(&self) -> Option<String> {
        match self {
            Plan::Wait { why, notes, .. } if notes.is_empty() => Some(why.clone()),
            Plan::Wait { why, notes, .. } => Some(format!("{why} ({})", notes.join("; "))),
            _ => None,
        }
    }
}

/// The first line a failing `nvidia-smi` printed (stdout, else stderr), when it failed (OK false).
pub fn smi_failure(ok: bool, stdout: &str, stderr: &str) -> Option<String> {
    if ok {
        return None;
    }
    let first = |t: &str| {
        t.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_owned)
    };
    Some(
        first(stdout)
            .or_else(|| first(stderr))
            .unwrap_or_else(|| "it failed".into()),
    )
}

/// The options a machine with no usable GPU is offered, as the doctor and the status word them.
pub fn no_gpu_options() -> Vec<String> {
    vec![
        "a pack or a remote GPU: `drgnx search import PACK`, or a `vectors` provider (the desktop's service); set search.no-gpu to \"pack\"".into(),
        "CPU indexing within a CPU limit: set search.no-gpu to \"cpu\" and search.cpu-limit to the share of the CPUs".into(),
        "CPU indexing only while the machine is idle: set search.no-gpu to \"cpu-idle\"".into(),
    ]
}

fn usable(d: &EngineDevice) -> bool {
    !d.software()
}

/// The engines to run. `LISTED` gives the devices an installed asset lists (none: it is not installed or does not
/// answer). `PICKS` are [`vendor_picks`]'s; RATES the measured speeds (they order the devices once every usable device
/// has one).
pub fn plan(
    picks: &[VendorPick],
    cfg: &Config,
    listed: &dyn Fn(&EngineAsset) -> Option<Vec<EngineDevice>>,
    rates: &Rates,
    on_battery: bool,
) -> Plan {
    let mut notes: Vec<String> = picks
        .iter()
        .filter_map(|p| {
            p.fallback.as_ref().map(|f| {
                format!(
                    "{}: Vulkan instead of the vendor build: {f}",
                    p.vendor.name()
                )
            })
        })
        .collect();
    let mut all: Vec<Member> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut waits: Vec<String> = Vec::new();
    for p in picks {
        if let Some(w) = &p.wait {
            waits.push(format!("{}: {w}", p.vendor.name()));
            continue;
        }
        match listed(p.asset) {
            None => missing.push(p.asset.id()),
            Some(devs) => all.extend(
                devs.into_iter()
                    .filter(|d| usable(d) && d.vendor() == p.vendor)
                    .map(|d| Member {
                        asset: p.asset,
                        device: d,
                    }),
            ),
        }
    }
    if all.is_empty() {
        if !waits.is_empty() {
            return Plan::Wait {
                why: waits.join("; "),
                cause: WaitCause::Vendor,
                options: Vec::new(),
                notes,
            };
        }
        if !missing.is_empty() {
            return Plan::Wait {
                why: format!(
                    "the engine is not installed or does not answer: {}",
                    missing.join(", ")
                ),
                // an asset with no program is not installed (a program that fails its listing is listed with no devices)
                cause: WaitCause::AssetMissing,
                options: Vec::new(),
                notes,
            };
        }
        let plan = no_gpu_plan(cfg, notes);
        // a vendor was picked, so its engine was listed and showed no usable device: the listing failed (a driver that
        // was busy), not the machine without a GPU
        return match plan {
            Plan::Wait {
                why,
                cause: WaitCause::NoGpuChoice,
                options,
                notes,
            } if !picks.is_empty() => Plan::Wait {
                why,
                cause: WaitCause::Listing,
                options,
                notes,
            },
            other => other,
        };
    }
    // another vendor runs meanwhile: the wait is a note
    notes.extend(waits);
    let measured = all
        .iter()
        .all(|m| rates.contains_key(&m.device.id) && rates[&m.device.id] > 0.0);
    all.sort_by(|a, b| {
        let order = if measured {
            rates[&b.device.id].total_cmp(&rates[&a.device.id])
        } else {
            b.device.rank().cmp(&a.device.rank())
        };
        order.then_with(|| a.device.id.cmp(&b.device.id))
    });
    let mut chosen: Vec<Member> = match &cfg.gpus {
        GpuSet::Fastest => all.iter().take(1).cloned().collect(),
        GpuSet::All => all.clone(),
        GpuSet::Count(n) => all.iter().take(*n).cloned().collect(),
        GpuSet::Ids(ids) => {
            let got: Vec<Member> = all
                .iter()
                .filter(|m| ids.contains(&m.device.id))
                .cloned()
                .collect();
            for id in ids
                .iter()
                .filter(|i| !got.iter().any(|m| &m.device.id == *i))
            {
                notes.push(format!("search.gpus names {id}, which no engine lists"));
            }
            got
        }
    };
    if chosen.is_empty() {
        chosen = all.iter().take(1).cloned().collect();
        notes.push("none of the GPUs search.gpus names is there: the fastest runs".into());
    }
    if on_battery {
        match cfg.battery {
            BatteryGpu::Pause => {
                return Plan::Wait {
                    why: "on battery: bulk indexing waits for AC (search.battery-gpu: \"igpu\" or \"dgpu\" runs on battery)".into(),
                    cause: WaitCause::OnBattery,
                    options: Vec::new(),
                    notes,
                };
            }
            BatteryGpu::Integrated => {
                chosen = all
                    .iter()
                    .filter(|m| m.device.integrated())
                    .take(1)
                    .cloned()
                    .collect();
                if chosen.is_empty() {
                    return Plan::Wait {
                        why: "on battery with no integrated GPU: bulk indexing waits for AC".into(),
                        cause: WaitCause::OnBattery,
                        options: Vec::new(),
                        notes,
                    };
                }
            }
            BatteryGpu::Discrete => {}
        }
    }
    let ask_more = if cfg.gpus == GpuSet::Fastest {
        all.iter()
            .filter(|m| !chosen.iter().any(|c| c.device.id == m.device.id))
            .map(|m| m.device.clone())
            .collect()
    } else {
        Vec::new()
    };
    Plan::Gpu {
        members: chosen,
        ask_more,
        notes,
    }
}

fn no_gpu_plan(cfg: &Config, mut notes: Vec<String>) -> Plan {
    match (cfg.no_gpu, engine_for(std::env::consts::OS, std::env::consts::ARCH)) {
        (NoGpu::Cpu | NoGpu::CpuIdle, Some(asset)) => {
            notes.push("no usable GPU: the CPU engine runs, as the user chose".into());
            Plan::Cpu {
                asset,
                idle_only: cfg.no_gpu == NoGpu::CpuIdle,
                notes,
            }
        }
        (NoGpu::Pack, _) => Plan::Wait {
            why: "no usable GPU: vectors come from a pack or a remote GPU (search.no-gpu is \"pack\")".into(),
            cause: WaitCause::PackOnly,
            options: Vec::new(),
            notes,
        },
        _ => Plan::Wait {
            why: "no usable GPU: bulk indexing waits for your choice".into(),
            cause: WaitCause::NoGpuChoice,
            options: no_gpu_options(),
            notes,
        },
    }
}

/// The pin: the devices the engine ran on and their measured rates, valid while the device list, the driver and the
/// engine tag are what they were. Another list measures again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pin {
    pub key: String,
    pub rates: Rates,
}

/// The key of a device list: change a device, a driver or the engine release and the rates are measured again.
pub fn pin_key(devices: &[EngineDevice], driver: Option<u32>, tag: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(tag.as_bytes());
    h.update(format!("{driver:?}").as_bytes());
    for d in devices {
        h.update(format!("\n{}|{}|{}", d.id, d.name, d.total_mib).as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Pin {
    /// The pin at PATH when its key is KEY; otherwise an empty one of that key.
    pub fn load(b: &saman::Blocking, path: &Path, key: &str) -> Pin {
        let read = || -> Option<Pin> {
            let v: Value = serde_json::from_slice(&eitri::fs::read(b, path).ok()?).ok()?;
            (v["key"] == key).then(|| Pin {
                key: key.to_owned(),
                rates: v["rates"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, r)| Some((k.clone(), r.as_f64()?)))
                    .collect(),
            })
        };
        read().unwrap_or_else(|| Pin {
            key: key.to_owned(),
            rates: Rates::new(),
        })
    }

    pub fn save(&self, b: &saman::Blocking, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.new");
        eitri::fs::write(
            b,
            &tmp,
            json!({"key": self.key, "rates": self.rates}).to_string(),
        )?;
        eitri::fs::rename(b, tmp, path)
    }
}

/// The assets a download must fetch for the plan's vendors under CFG: the fastest vendor's only (the default), or
/// every vendor's when more than the fastest GPU may run.
pub fn assets_to_install(picks: &[VendorPick], cfg: &Config) -> Vec<&'static EngineAsset> {
    let take = match cfg.gpus {
        GpuSet::Fastest => 1,
        _ => picks.len(),
    };
    let mut out: Vec<&'static EngineAsset> = Vec::new();
    for p in picks.iter().take(take) {
        if !out.contains(&p.asset) {
            out.push(p.asset);
        }
    }
    out
}

#[cfg(test)]
mod sysfs_tests {
    use super::*;

    /// A stand-in sysfs the way the kernel lays it out: `class/drm/cardN` is a link into `devices`, and its `device` is a
    /// link to the PCI device's folder, which holds the files.
    fn card(b: &saman::Blocking, sys: &Path, n: u32, vendor: &str) {
        let pci = sys.join(format!("devices/pci0000:00/0000:0{n}:00.0"));
        let drm = pci.join(format!("drm/card{n}"));
        eitri::fs::create_dir_all(b, &drm).unwrap();
        eitri::fs::write(b, pci.join("vendor"), format!("{vendor}\n")).unwrap();
        eitri::fs::create_dir_all(b, sys.join("class/drm")).unwrap();
        eitri::fs::symlink(b, &drm, sys.join(format!("class/drm/card{n}"))).unwrap();
        eitri::fs::symlink(b, &pci, drm.join("device")).unwrap();
    }

    /// Pattern D. Every `class/drm/cardN` and its `device` are links: the GPUs are found through them.
    #[test]
    fn gpus_are_found_through_the_kernels_links() {
        saman::entry(|b| {
            let sys = tempfile::tempdir().unwrap();
            card(b, sys.path(), 0, "0x10de");
            card(b, sys.path(), 1, "0x1002");
            let m = Machine::read_from(b, sys.path());
            let vendors: Vec<_> = m.gpus.iter().map(|g| g.vendor).collect();
            assert_eq!(vendors, [Vendor::Nvidia, Vendor::Amd]);
        })
        .unwrap();
    }

    /// Pattern D. A kfd node's `properties` is read through the `class/kfd/kfd` link.
    #[test]
    fn kfd_gfx_is_read_through_the_kernels_links() {
        saman::entry(|b| {
            let sys = tempfile::tempdir().unwrap();
            let topo = sys.path().join("devices/virtual/kfd/kfd/topology/nodes/1");
            eitri::fs::create_dir_all(b, &topo).unwrap();
            eitri::fs::write(b, topo.join("properties"), "gfx_target_version 110000\n").unwrap();
            eitri::fs::create_dir_all(b, sys.path().join("class/kfd")).unwrap();
            eitri::fs::symlink(
                b,
                sys.path().join("devices/virtual/kfd/kfd"),
                sys.path().join("class/kfd/kfd"),
            )
            .unwrap();
            assert_eq!(kfd_gfx(b, sys.path()), ["gfx1100"]);
        })
        .unwrap();
    }
}
