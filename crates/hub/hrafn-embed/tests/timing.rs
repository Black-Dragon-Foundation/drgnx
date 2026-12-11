//! Figures on a real GPU, for the budgets: `#[ignore]` rows that print their figures and assert the budget table's
//! constants (the desktop's: the Radeon, and the CPU row on 4 pinned cores). Through the GPU script, from a
//! worktree: `hrafn-gpu.sh BIN --ignored --test-threads=1 --nocapture`. They read `core/*.el` from the checkout: 512 chunks cut
//! at 1,800 non-whitespace characters, the corpus of the spike and its judgement.

use hrafn_embed::{Device, LocalEmbedder, MODELS, TOKEN_CAP, Tuning};
use std::path::PathBuf;
use std::time::Duration;

const WANT: usize = 512;

/// Built-in embedding on the desktop's Radeon, tokens per second at the default token budget.
const GPU_TOKENS_PER_S: f64 = 20_000.0;
/// The CPU fallback on 4 cores.
const CPU_TOKENS_PER_S: f64 = 680.0;
/// One built-in query embedding (95th percentile).
const QUERY_P95: Duration = Duration::from_millis(50);
/// Video memory the embedder holds at the 4,096-token budget, net of the desktop's.
const VRAM_MB: u64 = 800;
/// The stall probe (a stand-in for the compositor): no copy over a frame, the worst within 16 ms.
const FRAME_MS: f64 = 16.6;
const WORST_STALL_MS: f64 = 16.0;

fn adapter() -> String {
    std::env::var("DRGNX_TEST_ADAPTER").expect("DRGNX_TEST_ADAPTER names the adapter")
}

fn load_on(b: &saman::Blocking, device: Device, tuning: Tuning) -> LocalEmbedder {
    let spec = &MODELS[0];
    let dir =
        PathBuf::from(std::env::var("DRGNX_TEST_MODELS").expect("DRGNX_TEST_MODELS")).join(spec.id);
    LocalEmbedder::load_tuned(b, spec, &dir, &device, tuning).unwrap()
}

fn load(b: &saman::Blocking, tuning: Tuning) -> LocalEmbedder {
    load_on(b, Device::Gpu { adapter: adapter() }, tuning)
}

fn corpus(b: &saman::Blocking) -> Vec<String> {
    let mut files: Vec<_> = eitri::fs::read_dir(b, "../../../core")
        .unwrap()
        .map(|e| eitri::fs::canonicalize(b, e.unwrap().path()).unwrap())
        .filter(|p| p.extension().is_some_and(|e| e == "el"))
        .collect();
    files.sort();
    let mut all = Vec::new();
    for file in files {
        let text = eitri::read_string(b, &file, 1 << 28).unwrap_or_default();
        let (mut held, mut n) = (String::new(), 0);
        for line in text.lines() {
            held.push_str(line);
            held.push('\n');
            n += line.chars().filter(|c| !c.is_whitespace()).count();
            if n >= 1800 {
                all.push(std::mem::take(&mut held));
                n = 0;
            }
        }
        if n >= 600 {
            all.push(held);
        }
    }
    let step = (all.len() / WANT).max(1);
    all.into_iter().step_by(step).take(WANT).collect()
}

fn in_batches(ids: &[Vec<u32>], budget: usize) -> Vec<Vec<Vec<u32>>> {
    let (mut out, mut held) = (vec![Vec::new()], 0);
    for list in ids {
        if held + list.len() > budget {
            out.push(Vec::new());
            held = 0;
        }
        held += list.len();
        out.last_mut().unwrap().push(list.clone());
    }
    out
}

fn vram_mb(b: &saman::Blocking) -> u64 {
    let Ok(cards) = eitri::fs::read_dir(b, "/sys/class/drm") else {
        return 0;
    };
    let used = cards.flatten().filter_map(|c| {
        // `class/drm/cardN/device` is a link the kernel owns
        eitri::read_under_string(
            std::path::Path::new("/sys"),
            &c.path().join("device/mem_info_vram_used"),
            1 << 28,
        )
        .ok()
    });
    used.filter_map(|s| s.trim().parse::<u64>().ok())
        .sum::<u64>()
        >> 20
}

fn peak_rss(b: &saman::Blocking) -> String {
    let status = eitri::read_string(b, std::path::Path::new("/proc/self/status"), 1 << 28).unwrap();
    status
        .lines()
        .find(|l| l.starts_with("VmHWM"))
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn row(b: &saman::Blocking, name: &str, budget: usize, tuning: Tuning) {
    let before = vram_mb(b);
    let start = stund::real::instant();
    let mut model = load(b, tuning);
    let loaded = start.elapsed();
    let after_load = vram_mb(b).saturating_sub(before);
    let texts = corpus(b);
    let start = stund::real::instant();
    let ids: Vec<Vec<u32>> = texts.iter().map(|t| model.encode_doc(t)).collect();
    let tokenise = start.elapsed();
    let tokens: usize = ids.iter().map(Vec::len).sum();
    let batches = in_batches(&ids, budget);
    model.embed_ids(&batches[0]).unwrap(); // warm-up
    let (mut worst, mut peak) = (Duration::ZERO, before);
    let start = stund::real::instant();
    for batch in &batches {
        worst = worst.max(model.embed_ids(batch).unwrap().worst_submit);
        peak = peak.max(vram_mb(b));
    }
    let s = start.elapsed().as_secs_f64();
    annall::cli_out(&format!(
        "BENCH {name} budget={budget} load={loaded:?} chunks={} tokens={tokens} mean={:.0} tokenise={tokenise:?} batches={} chunks_per_s={:.2} tokens_per_s={:.0} worst_submit={worst:?} vram_after_load_mb={after_load} vram_delta_mb={} {}",
        ids.len(),
        tokens as f64 / ids.len() as f64,
        batches.len(),
        ids.len() as f64 / s,
        tokens as f64 / s,
        peak.saturating_sub(before),
        peak_rss(b),
    )).unwrap();
    if name == "default" && budget == TOKEN_CAP {
        let rate = tokens as f64 / s;
        assert!(
            rate >= GPU_TOKENS_PER_S,
            "{rate:.0} tokens/s under {GPU_TOKENS_PER_S}"
        );
        let vram = peak.saturating_sub(before);
        assert!(vram <= VRAM_MB, "{vram} MB of video memory over {VRAM_MB}");
    }
}

#[test]
#[ignore = "a real GPU's row"]
fn bench_tokens_per_s() {
    saman::entry(|b| {
        row(b, "default", TOKEN_CAP, Tuning::default());
        row(b, "default", 2048, Tuning::default());
        row(
            b,
            "checked",
            TOKEN_CAP,
            Tuning {
                checked: true,
                ..Default::default()
            },
        );
        row(
            b,
            "f32-weights",
            4096,
            Tuning {
                f32_weights: true,
                ..Default::default()
            },
        );
    })
    .unwrap();
}

/// Four threads, the spike's figures: 64 of the corpus's chunks, in single-chunk batches as the worker's CPU mode would.
#[test]
#[ignore = "a long row"]
fn bench_cpu() {
    saman::entry(|b| {
        let mut model = load_on(b, Device::Cpu { threads: 4 }, Tuning::default());
        let texts = corpus(b);
        let ids: Vec<Vec<u32>> = texts.iter().take(64).map(|t| model.encode_doc(t)).collect();
        let tokens: usize = ids.iter().map(Vec::len).sum();
        let start = stund::real::instant();
        for batch in in_batches(&ids, 1) {
            model.embed_ids(&batch).unwrap();
        }
        let s = start.elapsed().as_secs_f64();
        annall::cli_out(&format!(
        "BENCH cpu threads=4 chunks={} tokens={tokens} chunks_per_s={:.2} tokens_per_s={:.0} {}",
        ids.len(),
        ids.len() as f64 / s,
        tokens as f64 / s,
        peak_rss(b),
    ))
    .unwrap();
        let rate = tokens as f64 / s;
        query_times(&mut model, "cpu");
        annall::cli_out(&format!("after queries {}", peak_rss(b))).unwrap();
        assert!(
            rate >= CPU_TOKENS_PER_S,
            "{rate:.0} tokens/s under {CPU_TOKENS_PER_S}"
        );
    })
    .unwrap();
}

#[test]
#[ignore = "a real GPU's row"]
fn query_p95() {
    saman::entry(|b| {
        query_times(&mut load(b, Tuning::default()), "gpu");
    })
    .unwrap();
}

fn query_times(model: &mut LocalEmbedder, name: &str) {
    let queries = [
        "where is the timer removed when a module is turned off",
        "parse a stream of json lines",
        "debounce a keystroke function",
        "show a message without prompting",
    ];
    let mut times = Vec::new();
    for q in queries.iter().cycle().take(44) {
        let start = stund::real::instant();
        model.embed_query(q, None).unwrap();
        times.push(start.elapsed());
    }
    let mut times = times.split_off(4); // the first ones warm up
    times.sort();
    annall::cli_out(&format!(
        "QUERY {name} p50={:?} p95={:?} max={:?}",
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        times[times.len() - 1]
    ))
    .unwrap();
    let p95 = times[times.len() * 95 / 100];
    assert!(
        p95 <= QUERY_P95,
        "{name} query embedding p95 {p95:?} over {QUERY_P95:?}"
    );
}

/// The stand-in for a compositor: from its own process, a 64 KB copy on the same card every 8 ms.
#[test]
#[ignore = "started by stall_probe"]
fn probe_client() {
    let Ok(seconds) = std::env::var("HRAFN_PROBE_S") else {
        return;
    };
    let seconds: u64 = seconds.parse().unwrap();
    let want = adapter();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN | wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapters = pollster::block_on(
        instance.enumerate_adapters(wgpu::Backends::VULKAN | wgpu::Backends::METAL),
    );
    let adapter = adapters
        .into_iter()
        .find(|a| a.get_info().name.contains(&want))
        .unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 65536,
            usage,
            mapped_at_creation: false,
        })
    };
    let (from, to) = (
        buffer(wgpu::BufferUsages::COPY_SRC),
        buffer(wgpu::BufferUsages::COPY_DST),
    );
    let mut stalls = Vec::new();
    for _ in 0..seconds * 125 {
        let start = stund::real::instant();
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&from, 0, &to, 0, 65536);
        let index = queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .unwrap();
        stalls.push(start.elapsed().as_secs_f64() * 1e3);
        stund::real::sleep_blocking(Duration::from_millis(8));
    }
    stalls.sort_by(f64::total_cmp);
    let at = |q: usize| stalls[stalls.len() * q / 100];
    let over = stalls.iter().filter(|s| **s > 16.6).count();
    annall::cli_out(&format!(
        "PROBE n={} p50={:.2} p95={:.2} p99={:.2} max={:.2} ms; over 16.6 ms: {over}",
        stalls.len(),
        at(50),
        at(95),
        at(99),
        stalls[stalls.len() - 1]
    ))
    .unwrap();
}

#[test]
#[ignore = "a real GPU's row"]
fn stall_probe() {
    saman::entry(|b2| {
        let client = || {
            saman::spawn_thread("probe-client", |b| {
                let spec = draugr::Spec {
                    program: std::env::current_exe().unwrap(),
                    args: ["--ignored", "--exact", "probe_client", "--nocapture"]
                        .map(Into::into)
                        .to_vec(),
                    env: draugr::env::build(
                        &["PATH", "LANG", "LD_LIBRARY_PATH", stig::HOME_VAR],
                        &["WGPU_", "MESA_", "VK_", "DRI_"],
                        &[("HRAFN_PROBE_S", std::ffi::OsStr::new("20"))],
                    ),
                    cwd: None,
                    stdin_null: true,
                    pass_fds: Vec::new(),
                    new_session: false,
                };
                draugr::run(b, spec, Duration::from_secs(120)).unwrap()
            })
            .unwrap()
        };
        // The client alone, then against the embedder at each budget. The child's exit ends each round.
        let idle = saman::join(b2, client()).unwrap();
        annall::cli_out(&format!(
            "idle: {}",
            String::from_utf8_lossy(&idle.stdout)
                .lines()
                .find(|l| l.starts_with("PROBE"))
                .unwrap_or("?")
        ))
        .unwrap();
        let mut model = load(b2, Tuning::default());
        let ids: Vec<Vec<u32>> = corpus(b2).iter().map(|t| model.encode_doc(t)).collect();
        for budget in [2048, 4096] {
            let batches = in_batches(&ids, budget);
            let child = client();
            let mut worst = Duration::ZERO;
            'run: loop {
                for batch in &batches {
                    worst = worst.max(model.embed_ids(batch).unwrap().worst_submit);
                    if child.is_finished() {
                        break 'run;
                    }
                }
            }
            let output = saman::join(b2, child).unwrap();
            let line = String::from_utf8_lossy(&output.stdout);
            let probe = line.lines().find(|l| l.starts_with("PROBE")).unwrap_or("?");
            annall::cli_out(&format!("budget {budget}: worst submit {worst:?}; {probe}")).unwrap();
            if budget == TOKEN_CAP {
                let over: usize = probe
                    .rsplit("over 16.6 ms: ")
                    .next()
                    .and_then(|n| n.trim().parse().ok())
                    .expect("the probe's count of stalls over a frame");
                let max: f64 = probe
                    .split("max=")
                    .nth(1)
                    .and_then(|n| n.split_whitespace().next())
                    .and_then(|n| n.parse().ok())
                    .expect("the probe's worst stall");
                assert_eq!(over, 0, "{probe} (frame {FRAME_MS} ms)");
                assert!(max <= WORST_STALL_MS, "{probe}");
            }
        }
    })
    .unwrap();
}
