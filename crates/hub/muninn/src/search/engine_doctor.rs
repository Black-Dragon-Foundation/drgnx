//! `doctor`'s check of the local engine: do its shared libraries resolve, which device and backend does it name, and
//! when it names no GPU, why not.
//!
//! The engine is asked as it is run (`llama-server --list-devices` with its own folder on `LD_LIBRARY_PATH`), plus
//! `ldd` for the libraries; the machine's facts (device nodes, groups, Vulkan drivers) come in as a [`Host`] so a test
//! states them. A GPU that is not used is never silent: a CPU engine would index at a fraction of the speed.

use crate::proc::Command;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long `--list-devices` and `ldd` may take.
const ASK_WAIT: Duration = Duration::from_secs(20);

/// What the machine offers a GPU engine.
#[derive(Clone, Debug, Default)]
pub struct Host {
    /// `/dev/kfd` exists (ROCm's compute node).
    pub kfd: bool,
    /// The render nodes (`/dev/dri/renderD*`) and whether this user may open them.
    pub render_nodes: Vec<(PathBuf, bool)>,
    /// How many Vulkan ICD files (`icd.d/*.json`) the loader would find.
    pub vulkan_icds: usize,
    /// The names of the groups this user is in.
    pub groups: Vec<String>,
}

impl Host {
    /// This machine's facts.
    pub fn read(b: &saman::Blocking) -> Host {
        let mut render_nodes: Vec<(PathBuf, bool)> = eitri::fs::read_dir(b, "/dev/dri")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
            .map(|e| {
                let p = e.path();
                // whether this user may open the node read-write, asked without opening the device
                let ok = rustix::fs::access(
                    &p,
                    rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
                )
                .is_ok();
                (p, ok)
            })
            .collect();
        render_nodes.sort();
        let icds = ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"]
            .iter()
            .filter_map(|d| eitri::fs::read_dir(b, d).ok())
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .count();
        let groups = Command::new("id")
            .arg("-Gn")
            .output(b)
            .ok()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Host {
            kfd: eitri::fs::present(b, Path::new("/dev/kfd")),
            render_nodes,
            vulkan_icds: icds,
            groups,
        }
    }
}

/// What the check found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Shared libraries the engine needs and the loader cannot find (`libssl.so.3`).
    pub missing_libs: Vec<String>,
    /// The devices the engine names, `Vulkan0: AMD Radeon RX 7900 XTX (RADV NAVI31) (24560 MiB)`.
    pub devices: Vec<String>,
    /// The backend of the first GPU device (`Vulkan`, `ROCm`, `CUDA`, `Metal`), none when no GPU is named.
    pub backend: Option<String>,
    /// A GPU device is named (a software rasteriser does not count).
    pub gpu: bool,
    /// Why no GPU is named (empty when one is), one reason per line.
    pub why_not: Vec<String>,
}

impl Report {
    /// The doctor's JSON section.
    pub fn json(&self) -> Value {
        json!({
            "missing_libs": self.missing_libs,
            "devices": self.devices,
            "backend": self.backend,
            "gpu": self.gpu,
            "why_not": self.why_not,
        })
    }

    /// The doctor's text lines.
    pub fn lines(&self) -> String {
        lines_of(&self.json())
    }
}

/// The doctor's text lines of a [`Report::json`] section.
pub fn lines_of(v: &Value) -> String {
    let strings = |k: &str| -> Vec<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect()
    };
    let mut out = String::new();
    let missing = strings("missing_libs");
    if !missing.is_empty() {
        out.push_str(&format!(
            "\nengine: libraries missing: {} (install them, or put them on its library path)",
            missing.join(", ")
        ));
    }
    match (v["backend"].as_str(), v["gpu"] == true) {
        (Some(b), true) => out.push_str(&format!(
            "\nengine: {b} on {}",
            strings("devices").first().map_or("?", String::as_str)
        )),
        _ => out.push_str("\nengine: no GPU in use (it would run on the CPU)"),
    }
    for w in strings("why_not") {
        out.push_str(&format!("\nengine: {w}"));
    }
    out
}

/// The library path an engine runs with: its own folder and every folder beside that one which holds shared libraries
/// (a CUDA build's runtime archive unpacks next to the release's folder).
pub fn lib_path(b: &saman::Blocking, server: &Path) -> std::ffi::OsString {
    let own = server.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut dirs = vec![own.clone()];
    if let Some(bin) = own.parent() {
        let mut siblings: Vec<PathBuf> = eitri::fs::read_dir(b, bin)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| eitri::fs::is_dir(b, p) && p != &own)
            .filter(|p| {
                eitri::fs::read_dir(b, p)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .any(|f| f.file_name().to_string_lossy().contains(".so"))
            })
            .collect();
        siblings.sort();
        dirs.extend(siblings);
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| own.into_os_string())
}

/// [`lib_path`] for async code: it runs on a blocking class.
pub async fn lib_path_async(server: &Path) -> std::ffi::OsString {
    let server = server.to_path_buf();
    let own = server
        .parent()
        .unwrap_or(Path::new("."))
        .as_os_str()
        .to_owned();
    saman::blocking::FS
        .run("muninn-lib-path", move |b| lib_path(b, &server))
        .await
        .unwrap_or(own)
}

/// The text of `SERVER --list-devices` (stdout and stderr), empty when it did not run.
pub fn list_devices(b: &saman::Blocking, server: &Path) -> String {
    ask(
        b,
        Command::new(server)
            .arg("--list-devices")
            .env("LD_LIBRARY_PATH", lib_path(b, server)),
    )
    .map(|(o, e)| format!("{o}\n{e}"))
    .unwrap_or_default()
}

/// What the vendor's runtime needs on the machine, named when its libraries are missing (upstream's ROCm build bundles
/// none; its CUDA build needs a driver new enough, [`hrafn_embed::EngineAsset::min_driver`]).
fn runtime_hint(backend: &str, missing: &[String]) -> Option<String> {
    let rocm = |n: &String| {
        [
            "libamdhip64",
            "libhipblas",
            "librocblas",
            "libhsa-runtime64",
            "librocsolver",
            "libhipblaslt",
            "libamd_comgr",
        ]
        .iter()
        .any(|p| n.starts_with(p))
    };
    match backend {
        "rocm" if missing.iter().any(rocm) => Some(
            "the ROCm build needs the ROCm 7.x libraries on this machine (upstream's asset bundles none): install your distribution's rocm-hip, hipblas, rocblas, rocsolver and rocm-runtime packages, or AMD's ROCm"
                .into(),
        ),
        "cuda" if missing.iter().any(|n| n.starts_with("libcuda.")) => Some(
            "libcuda.so is the NVIDIA driver's own: install or update the NVIDIA driver (the CUDA build needs the driver named in its row)"
                .into(),
        ),
        "cuda" if missing.iter().any(|n| n.starts_with("libcudart") || n.starts_with("libcublas")) => Some(
            "the CUDA runtime libraries are missing: the engine's runtime archive was not unpacked beside it (install the engine again)"
                .into(),
        ),
        _ => None,
    }
}

/// The doctor's lines of the engine section ([`crate::doctor`]): the first installed asset's check as [`lines_of`], then the
/// vendor builds that are not installed, the plan (devices, or why none runs and the user's options), the limits.
pub fn section_lines(v: &Value) -> String {
    let strings = |x: &Value| -> Vec<String> {
        x.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect()
    };
    let mut out = if v["installed"] == true {
        lines_of(v)
    } else {
        String::new()
    };
    for p in v["vendors"].as_array().into_iter().flatten() {
        let fb = p["fallback"]
            .as_str()
            .map(|f| format!(" (Vulkan, not the vendor build: {f})"))
            .unwrap_or_default();
        out.push_str(&format!(
            "\nengine: {} GPU x{}: {}{fb}",
            p["vendor"].as_str().unwrap_or("?"),
            p["gpus"],
            p["asset"].as_str().unwrap_or("?")
        ));
    }
    for a in v["assets"].as_array().into_iter().flatten() {
        if a["installed"] == false {
            out.push_str(&format!(
                "\nengine: {} is not installed ({} bytes to download: `ratatoskr search download MODEL` lists it)",
                a["asset"].as_str().unwrap_or("?"),
                a["bytes"]
            ));
        }
    }
    let plan = &v["plan"];
    match plan["mode"].as_str() {
        Some("gpu") => {
            for m in plan["members"].as_array().into_iter().flatten() {
                out.push_str(&format!(
                    "\nengine: pinned to {} ({}, {} MiB) with --split-mode none",
                    m["device"].as_str().unwrap_or("?"),
                    m["name"].as_str().unwrap_or("?"),
                    m["vram_mib"]
                ));
            }
            for g in strings(&plan["ask_more"]) {
                out.push_str(&format!(
                    "\nengine: also usable, not used: {g} (search.gpus \"all\" or \"top:N\" adds GPUs)"
                ));
            }
        }
        Some(m @ ("cpu" | "cpu-idle")) => {
            out.push_str(&format!(
                "\nengine: running on the CPU, by your choice ({m})"
            ));
        }
        Some("wait") => {
            out.push_str(&format!(
                "\nengine: waiting: {}",
                plan["why"].as_str().unwrap_or("?")
            ));
            for o in strings(&plan["options"]) {
                out.push_str(&format!("\nengine: option: {o}"));
            }
        }
        _ => {}
    }
    for n in strings(&plan["notes"]) {
        out.push_str(&format!("\nengine: {n}"));
    }
    let l = &v["limits"];
    let set: Vec<String> = [
        ("cpu", "cpu_percent", "%"),
        ("memory", "memory_mib", " MiB"),
        ("vram", "vram_mib", " MiB"),
        ("gpu busy", "gpu_busy", "%"),
    ]
    .iter()
    .filter(|(_, k, _)| !l[*k].is_null())
    .map(|(n, k, u)| format!("{n} {}{u}", l[*k]))
    .collect();
    if !set.is_empty() {
        out.push_str(&format!("\nengine: limits: {}", set.join(", ")));
    }
    match v["keep_warm"].as_str() {
        Some("always") => out.push_str(
            "\nengine: setting keep-warm \"always\": the hub starts the engine when it chooses it and keeps it up, holding its video memory (about 1.9 GB for the 0.6B model at 8,192 tokens); `search status` says what its process does now",
        ),
        Some(m) => out.push_str(&format!(
            "\nengine: started on demand (search.engine.keep-warm \"{m}\"): ended after five idle minutes"
        )),
        None => {}
    }
    for e in strings(&v["settings_errors"]) {
        out.push_str(&format!("\nengine: setting refused: {e}"));
    }
    out
}

/// Runs CMD with a limit of [`ASK_WAIT`]: its stdout and (the tail of) its stderr, or none when it could not start or
/// did not finish (its process group is ended at the limit).
fn ask(b: &saman::Blocking, cmd: &mut Command) -> Option<(String, String)> {
    let out = cmd.deadline(ASK_WAIT).output(b).ok()?;
    Some((
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// The GPU backend a device line names (`ROCm0: ...` is `ROCm`), none for `CPU`.
fn device_backend(line: &str) -> Option<String> {
    let (head, _) = line.split_once(": ")?;
    let name = head.trim_end_matches(|c: char| c.is_ascii_digit());
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic()) && name != "CPU")
        .then(|| name.to_owned())
}

/// A software rasteriser is no GPU: the engine on it runs at CPU speed.
fn software(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    ["llvmpipe", "lavapipe", "swiftshader", "software"]
        .iter()
        .any(|s| l.contains(s))
}

/// Checks SERVER (a `llama-server`) built for BACKEND (`vulkan`, `rocm`, `cuda`, `metal`) against HOST. LDD is the
/// program that lists libraries.
pub fn check(b: &saman::Blocking, server: &Path, backend: &str, ldd: &Path, host: &Host) -> Report {
    let mut r = Report::default();
    let missing = |name: &str, r: &mut Report| {
        if !r.missing_libs.iter().any(|m| m == name) {
            r.missing_libs.push(name.to_owned());
        }
    };
    if let Some((out, _)) = ask(
        b,
        Command::new(ldd)
            .arg(server)
            .env("LD_LIBRARY_PATH", lib_path(b, server)),
    ) {
        for l in out.lines().filter(|l| l.contains("=> not found")) {
            if let Some(name) = l.split_whitespace().next() {
                missing(name, &mut r);
            }
        }
    }
    let text = list_devices(b, server);
    for l in text.lines() {
        if let Some(rest) = l.split_once("error while loading shared libraries: ")
            && let Some((name, _)) = rest.1.split_once(':')
        {
            missing(name.trim(), &mut r);
        }
    }
    r.devices = text
        .lines()
        .map(str::trim)
        .filter(|l| device_backend(l).is_some() || l.starts_with("CPU"))
        .map(str::to_owned)
        .collect();
    let gpu = r
        .devices
        .iter()
        .find(|d| device_backend(d).is_some() && !software(d));
    r.gpu = gpu.is_some();
    r.backend = gpu.and_then(|d| device_backend(d));
    if r.gpu {
        return r;
    }
    if !r.missing_libs.is_empty() {
        r.why_not.push(format!(
            "the engine cannot load {}",
            r.missing_libs.join(", ")
        ));
        if let Some(h) = runtime_hint(backend, &r.missing_libs) {
            r.why_not.push(h);
        }
    }
    if backend == "rocm" && !host.kfd {
        r.why_not.push(
            "there is no /dev/kfd (the ROCm driver's compute node; in a container, pass it in)"
                .into(),
        );
    }
    if backend != "metal" {
        if host.render_nodes.is_empty() {
            r.why_not
                .push("there is no render node in /dev/dri (no GPU driver loaded, or the container has none)".into());
        }
        let in_group = host.groups.iter().any(|g| g == "render" || g == "video");
        for (node, _) in host.render_nodes.iter().filter(|(_, ok)| !ok) {
            r.why_not.push(if in_group {
                format!(
                    "this user cannot open {}: check its permissions",
                    node.display()
                )
            } else {
                format!(
                    "this user cannot open {}: add them to the render or video group",
                    node.display()
                )
            });
        }
    }
    if backend == "vulkan" && host.vulkan_icds == 0 {
        r.why_not
            .push("no Vulkan driver (ICD file) is installed under /usr/share/vulkan/icd.d".into());
    }
    let lower = text.to_ascii_lowercase();
    if [
        "driver version is insufficient",
        "incompatible driver",
        "error_incompatible_driver",
        "driver is too old",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        r.why_not
            .push("the GPU driver is too old for the engine's build (update the driver)".into());
    }
    if r.why_not.is_empty() {
        r.why_not
            .push("the engine names no GPU device (--list-devices lists none)".into());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A script named NAME in DIR that prints BODY's lines (a fake engine or `ldd`).
    fn script(b: &saman::Blocking, dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        eitri::fs::write(b, &p, format!("#!/bin/sh\n{body}\n")).unwrap();
        eitri::fs::set_permissions(b, &p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    const CLEAN_LDD: &str = "echo '\tlibc.so.6 => /lib64/libc.so.6 (0x1)'";

    fn gpu_host() -> Host {
        Host {
            kfd: true,
            render_nodes: vec![(PathBuf::from("/dev/dri/renderD128"), true)],
            vulkan_icds: 1,
            groups: vec!["render".into(), "video".into()],
        }
    }

    #[test]
    fn a_missing_library_is_named() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ldd = script(b,
            d.path(),
            "ldd",
            "echo '\tlibssl.so.3 => not found'; echo '\tlibc.so.6 => /lib64/libc.so.6 (0x1)'; echo '\tlibcrypto.so.3 => not found'",
        );
        let server = script(b, d.path(), "llama-server", "echo 'Available devices:'");
        let r = check(b, &server, "vulkan", &ldd, &gpu_host());
        assert_eq!(r.missing_libs, ["libssl.so.3", "libcrypto.so.3"]);
    }).unwrap();
    }

    #[test]
    fn a_loader_error_names_the_library_too() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
        let server = script(b,
            d.path(),
            "llama-server",
            "echo 'llama-server: error while loading shared libraries: libssl.so.3: cannot open shared object file: No such file or directory' >&2; exit 127",
        );
        let r = check(b, &server, "vulkan", &ldd, &gpu_host());
        assert_eq!(r.missing_libs, ["libssl.so.3"]);
        assert!(!r.gpu);
    }).unwrap();
    }

    #[test]
    fn the_device_and_backend_in_use_are_named() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
        let server = script(b,
            d.path(),
            "llama-server",
            "echo 'Available devices:'; echo '  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 24400 MiB free)'",
        );
        let r = check(b, &server, "rocm", &ldd, &gpu_host());
        assert!(r.gpu, "{r:?}");
        assert_eq!(r.backend.as_deref(), Some("ROCm"));
        assert_eq!(
            r.devices,
            ["ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 24400 MiB free)"]
        );
        assert!(r.why_not.is_empty());
        assert!(r.lines().contains("ROCm on ROCm0: AMD Radeon RX 7900 XTX"));
    }).unwrap();
    }

    #[test]
    fn the_engine_runs_with_its_own_folder_on_the_library_path() {
        saman::entry(|b| {
            // the engine's folder sits in a folder of the test's own: the library path also names the siblings of the
            // engine's folder that hold libraries, and the folder above a temp folder is the whole temp area (another
            // test's folders, with libraries of their own, are siblings there)
            let d = tempfile::tempdir().unwrap();
            let own = d.path().join("engine");
            eitri::fs::create_dir_all(b, &own).unwrap();
            let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
            let server = script(
                b,
                &own,
                "llama-server",
                "echo 'Available devices:'; echo \"  Vulkan0: seen via $LD_LIBRARY_PATH\"",
            );
            let r = check(b, &server, "vulkan", &ldd, &gpu_host());
            assert_eq!(r.devices, [format!("Vulkan0: seen via {}", own.display())]);
        })
        .unwrap();
    }

    #[test]
    fn a_software_rasteriser_is_not_a_gpu() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
        let server = script(b,
            d.path(),
            "llama-server",
            "echo 'Available devices:'; echo '  Vulkan0: llvmpipe (LLVM 19.1.0, 256 bits) (31000 MiB)'",
        );
        let r = check(b, &server, "vulkan", &ldd, &gpu_host());
        assert!(!r.gpu);
        assert_eq!(r.backend, None);
        assert!(!r.why_not.is_empty());
    }).unwrap();
    }

    #[test]
    fn no_kfd_is_why_rocm_has_no_gpu() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
            let server = script(b, d.path(), "llama-server", "echo 'Available devices:'");
            let host = Host {
                kfd: false,
                ..gpu_host()
            };
            let r = check(b, &server, "rocm", &ldd, &host);
            assert!(!r.gpu);
            assert!(
                r.why_not.iter().any(|w| w.contains("/dev/kfd")),
                "{:?}",
                r.why_not
            );
        })
        .unwrap();
    }

    #[test]
    fn no_vulkan_driver_is_why_vulkan_has_no_gpu() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
            let server = script(b, d.path(), "llama-server", "echo 'Available devices:'");
            let host = Host {
                vulkan_icds: 0,
                ..gpu_host()
            };
            let r = check(b, &server, "vulkan", &ldd, &host);
            assert!(
                r.why_not.iter().any(|w| w.contains("Vulkan driver")),
                "{:?}",
                r.why_not
            );
        })
        .unwrap();
    }

    #[test]
    fn a_node_the_user_cannot_open_names_the_groups() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
            let server = script(b, d.path(), "llama-server", "echo 'Available devices:'");
            let host = Host {
                render_nodes: vec![(PathBuf::from("/dev/dri/renderD128"), false)],
                groups: vec!["users".into()],
                ..gpu_host()
            };
            let r = check(b, &server, "vulkan", &ldd, &host);
            let w = r.why_not.join("\n");
            assert!(
                w.contains("renderD128") && w.contains("render") && w.contains("video"),
                "{w}"
            );
        })
        .unwrap();
    }

    #[test]
    fn no_render_node_is_named() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
            let server = script(b, d.path(), "llama-server", "echo 'Available devices:'");
            let host = Host {
                render_nodes: vec![],
                ..gpu_host()
            };
            let r = check(b, &server, "vulkan", &ldd, &host);
            assert!(
                r.why_not.iter().any(|w| w.contains("/dev/dri")),
                "{:?}",
                r.why_not
            );
        })
        .unwrap();
    }

    #[test]
    fn a_driver_too_old_is_named_from_the_engine_log() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ldd = script(b, d.path(), "ldd", CLEAN_LDD);
        let server = script(b,
            d.path(),
            "llama-server",
            "echo 'ggml_cuda_init: failed to initialize CUDA: CUDA driver version is insufficient for CUDA runtime version' >&2; echo 'Available devices:'",
        );
        let r = check(b, &server, "cuda", &ldd, &gpu_host());
        assert!(!r.gpu);
        assert!(
            r.why_not.iter().any(|w| w.contains("driver is too old")),
            "{:?}",
            r.why_not
        );
    }).unwrap();
    }
}
