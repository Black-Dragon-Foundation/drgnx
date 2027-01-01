//! "A game or training job holds the GPU": the engine's hold (the manager's ruling, 2026-11-24).
//!
//! Two signals, either of which pauses the engine after the batch it is on, with the reason in `search status`; the
//! engine goes on when both clear:
//!
//! 1. **Another process works on the device.** NVIDIA: NVML's process utilisation, read in this process by `skynja`
//!    (what `nvidia-smi pmon` shows: compute and graphics contexts with their SM share; no program is run). AMD and Intel: the DRM `fdinfo` of every process (`drm-pdev`, `drm-client-id`
//!    and the `drm-engine-gfx` / `drm-engine-compute` nanoseconds), two samples apart. Our own engine processes never
//!    count. A context that sits idle (a compositor's, a browser's) does not hold the device: the process must use at
//!    least [`BUSY_PCT`] percent of an engine over the sample.
//! 2. **Another program took video memory**: the device's free memory fell, since the engine started, by at least half
//!    of what the engine needs ([`super::engine_limits::vram_need_mib`]). The hub's own engines never count: their
//!    memory ([`Ours`], while each lives) is counted back into both readings.
//!
//! The free memory is read without a GPU context where the machine allows it ([`free_native`]: NVML in this process,
//! the amdgpu driver's `mem_info_vram_*`), else by the engine's `--list-devices` (a process
//! with a GPU context of its own, about 118 MB, up to 20 s). Either way one read runs per device at a time ([`reading`]):
//! the requests that come while it runs share its answer, and nothing is kept after it. (On 2026-11-28 a read per
//! request, each probe's own memory read as taken, kept the engine held while 87 probes, about 10 GB, filled the
//! laptop's memory.)
//!
//! The judgments are pure over the readings, so tests state the lists; [`Probe`] reads this machine.

use std::collections::BTreeMap;
use std::time::Duration;

/// The share of one GPU engine a foreign process uses at least for the device to count as held, in percent.
pub const BUSY_PCT: f64 = 10.0;
/// How often the engine looks again while it is held (and at most between two looks while it works).
pub const HOLD_POLL: Duration = Duration::from_secs(5);
/// The longest wait between two looks while it stays held.
pub const HOLD_POLL_CAP: Duration = Duration::from_secs(30);

/// How long a held engine waits before it looks again, after the LOOKS-th look in a row that found the device held (1 is
/// the first): [`HOLD_POLL`], doubling, up to [`HOLD_POLL_CAP`]. A look that finds the device free starts the count
/// again.
pub fn hold_wait(looks: u32) -> Duration {
    let doublings = looks.saturating_sub(1).min(31);
    HOLD_POLL
        .checked_mul(1 << doublings)
        .map_or(HOLD_POLL_CAP, |d| d.min(HOLD_POLL_CAP))
}

/// One process's DRM client: what `fdinfo` says of one open GPU file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    pub pid: i32,
    pub name: String,
    /// The client id the driver gave this open file.
    pub id: u64,
    /// The PCI address (`drm-pdev`).
    pub pdev: String,
    /// The nanoseconds its gfx and compute engines have run, summed.
    pub busy_ns: u64,
}

/// A process's `fdinfo` file as a DRM client, when it is one (`drm-driver:`, `drm-pdev:` and `drm-client-id:` are
/// there; the engine lines are the driver's).
pub fn parse_fdinfo(pid: i32, name: &str, text: &str) -> Option<Client> {
    let mut driver = None;
    let (mut pdev, mut id) = (None, None);
    let mut busy = 0u64;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k {
            "drm-driver" => driver = Some(v.to_owned()),
            "drm-pdev" => pdev = Some(v.to_owned()),
            "drm-client-id" => id = v.parse().ok(),
            "drm-engine-gfx" | "drm-engine-compute" | "drm-engine-render" => {
                busy += v
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
                    .unwrap_or(0);
            }
            _ => {}
        }
    }
    driver?;
    Some(Client {
        pid,
        name: name.to_owned(),
        id: id?,
        pdev: pdev?,
        busy_ns: busy,
    })
}

/// The NVML of this process, loaded on the first look (a machine without the driver's library has none: its answers are
/// the same as a machine without `nvidia-smi`'s, nothing held and no free memory read).
fn nvml() -> Option<&'static skynja::Nvml> {
    static NVML: std::sync::OnceLock<Option<skynja::Nvml>> = std::sync::OnceLock::new();
    NVML.get_or_init(skynja::Nvml::load).as_ref()
}

/// The processes (name and pid) that used at least [`BUSY_PCT`] percent of an engine of the device at PDEV between the
/// samples BEFORE and AFTER, ELAPSED apart; OWN are our engines' pids, which never count.
pub fn busy_clients(
    before: &[Client],
    after: &[Client],
    elapsed: Duration,
    pdev: &str,
    own: &[i32],
) -> Vec<String> {
    let secs_ns = elapsed.as_secs_f64() * 1e9;
    if secs_ns <= 0.0 {
        return Vec::new();
    }
    let was: BTreeMap<(i32, u64), u64> =
        before.iter().map(|c| ((c.pid, c.id), c.busy_ns)).collect();
    // one process may hold several clients: its busy time is the sum
    let mut per_pid: BTreeMap<i32, (String, f64)> = BTreeMap::new();
    for c in after
        .iter()
        .filter(|c| c.pdev == pdev && !own.contains(&c.pid))
    {
        let Some(&b) = was.get(&(c.pid, c.id)) else {
            continue;
        };
        let used = c.busy_ns.saturating_sub(b) as f64 / secs_ns * 100.0;
        per_pid.entry(c.pid).or_insert((c.name.clone(), 0.0)).1 += used;
    }
    per_pid
        .into_iter()
        .filter(|(_, (_, pct))| *pct >= BUSY_PCT)
        .map(|(pid, (name, _))| format!("{name} (pid {pid})"))
        .collect()
}

/// The processes among BUSY (what NVML says of a card: compute and graphics contexts alike) that use at least
/// [`BUSY_PCT`] percent of the SM, but not OWN pids.
pub fn busy_nvidia(busy: &[skynja::Busy], own: &[i32]) -> Vec<String> {
    busy.iter()
        .filter(|b| !own.contains(&b.pid) && f64::from(b.sm_percent) >= BUSY_PCT)
        .map(|b| format!("{} (pid {})", b.name, b.pid))
        .collect()
}

/// The video memory signal: another program took at least half of the engine's need (NEED MiB) since the engine started.
/// BASELINE is the device's free MiB just after the start (with the engine's own memory in), FREE the free MiB now;
/// either unknown: no signal. (Free memory under the need itself would be no signal: the engine holds its own share.)
pub fn vram_taken(baseline: Option<u64>, free: Option<u64>, need: u64) -> Option<String> {
    let (b, f) = (baseline?, free?);
    let took = b.saturating_sub(f);
    (took >= need.div_ceil(2)).then(|| {
        format!(
            "{took} MiB of video memory was taken since the engine started (only {f} MiB is free): another program uses the GPU"
        )
    })
}

/// Why the device is held, from the busy processes.
pub fn busy_reason(names: &[String]) -> Option<String> {
    (!names.is_empty()).then(|| {
        format!(
            "{} uses the GPU (a game or a job): indexing waits until it stops",
            names.join(", ")
        )
    })
}

/// Reads a device's free video memory in MiB; none when this way cannot tell. It runs on a blocking thread, whose token
/// it gets.
pub type FreeFn = std::sync::Arc<dyn Fn(&saman::Blocking, &str) -> Option<u64> + Send + Sync>;

/// DEVICE's free video memory in MiB without a GPU context of its own (a CUDA context costs a probe about 118 MB and
/// takes the very memory it measures): NVML, read in this process, for a CUDA device (no process is run), the driver's
/// `mem_info_vram_total` and `mem_info_vram_used` for an AMD one (ROCm, Vulkan); none when neither tells. Blocking.
pub fn free_native(b: &saman::Blocking, device: &str) -> Option<u64> {
    let index: u32 = device
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .ok()?;
    if device.starts_with("CUDA") {
        return nvml()?.free_mib(index as usize);
    }
    let dir = std::path::Path::new(crate::platform::SYS)
        .join("bus/pci/devices")
        .join(drm_pdev(b, index)?);
    let read = |f: &str| -> Option<u64> {
        eitri::fs::read_to_string(b, dir.join(f))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let (total, used) = (read("mem_info_vram_total")?, read("mem_info_vram_used")?);
    Some(total.saturating_sub(used) / (1024 * 1024))
}

/// One read in flight: answered once, by its probe.
type Read = std::sync::Arc<tokio::sync::watch::Sender<Option<Option<u64>>>>;

/// The video memory of the hub's own engines, by device, in MiB: each engine's [`Ours`] adds its share while it lives.
type OursTable = std::sync::Arc<std::sync::Mutex<BTreeMap<String, u64>>>;

/// The hub's devices as its engines share them (one owner, held by the hub's search and handed to every engine's spec):
/// the reads in flight, by device (at most one probe each, whatever the number of engines and requests), and the video
/// memory of the hub's own engines.
#[derive(Default)]
pub struct Devices {
    readings: std::sync::Mutex<BTreeMap<String, Read>>,
    ours: OursTable,
}

impl Devices {
    /// The free memory of KEY's device as READ (a blocking probe) gives it. A read in flight is shared: a caller that
    /// comes while one runs waits for its answer, and none starts a second. Nothing is kept after the answer: the next
    /// read probes again (a reading belongs to its probe, never to a time). The probe runs on, for the others, when a
    /// caller gives up.
    pub async fn reading<F>(self: &std::sync::Arc<Self>, key: &str, read: F) -> Option<u64>
    where
        F: FnOnce(&saman::Blocking) -> Option<u64> + Send + 'static,
    {
        let mut answer = {
            let mut m = saman::lock(&self.readings);
            match m.get(key) {
                Some(r) => r.subscribe(),
                None => {
                    let r: Read = std::sync::Arc::new(tokio::sync::watch::Sender::new(None));
                    let answer = r.subscribe();
                    m.insert(key.to_owned(), r.clone());
                    let key = key.to_owned();
                    let me = self.clone();
                    drop(crate::clock::spawn_untracked(
                        "search:vram-read",
                        async move {
                            let got = crate::clock::blocking(read).await.ok().flatten();
                            // out of the table before it answers: a read asked from now on probes anew
                            saman::lock(&me.readings).remove(&key);
                            r.send_replace(Some(got));
                        },
                    ));
                    answer
                }
            }
        };
        crate::clock::real(answer.wait_for(Option::is_some))
            .await
            .ok()
            .and_then(|v| v.flatten())
    }

    /// The callers waiting on KEY's read in flight (none when none runs).
    pub fn readings_waiting(&self, key: &str) -> usize {
        saman::lock(&self.readings)
            .get(key)
            .map_or(0, |r| r.receiver_count())
    }

    /// The video memory of the hub's own engines on DEVICE, in MiB: the hold counts it back into the free memory, so
    /// our own engines (a second project's, a pool's) never read as another program.
    pub fn ours(&self, device: &str) -> u64 {
        saman::lock(&self.ours).get(device).copied().unwrap_or(0)
    }

    /// MIB of DEVICE counted as the hub's own while the answer lives (it lives with the engine's process).
    pub fn claim(&self, device: &str, mib: u64) -> Ours {
        *saman::lock(&self.ours)
            .entry(device.to_owned())
            .or_insert(0) += mib;
        Ours {
            table: self.ours.clone(),
            device: device.to_owned(),
            mib,
        }
    }
}

/// One engine's video memory, counted as the hub's own while this lives.
pub struct Ours {
    table: OursTable,
    device: String,
    mib: u64,
}

impl Drop for Ours {
    fn drop(&mut self) {
        let mut m = saman::lock(&self.table);
        if let Some(v) = m.get_mut(&self.device) {
            *v = v.saturating_sub(self.mib);
            if *v == 0 {
                m.remove(&self.device);
            }
        }
    }
}

/// Looks begun; the last look's number, device, own pids and answer.
type Said = (u64, Option<(u64, String, Vec<i32>, Option<String>)>);

/// The DRM clients as the last look read them, and when: the next look measures the busy time between the two.
struct Sample {
    at: stund::real::Instant,
    clients: Vec<Client>,
}

/// This machine's look at the device: what a [`super::engine::EngineSpec`]'s `hold` runs.
pub struct Probe {
    last: std::sync::Mutex<Option<Sample>>,
    /// Looks begun, and the last answer with the number of the look that gave it, its device and its own pids. One
    /// look runs at a time (an AMD look measures between two samples): a caller that waited for one of its device begun
    /// after it asked takes its answer; nothing older is ever returned (no time to live).
    said: std::sync::Mutex<Said>,
    looking: saman::Serial,
}

impl Default for Probe {
    fn default() -> Self {
        Probe::new()
    }
}

impl Probe {
    pub fn new() -> Probe {
        Probe {
            last: std::sync::Mutex::new(None),
            said: std::sync::Mutex::new((0, None)),
            looking: saman::Serial::new(),
        }
    }

    /// The processes other than OWN that work on DEVICE (a llama.cpp device id: `CUDA0`, `ROCm0`, `Vulkan1`), as a
    /// reason; none when none does or when this machine cannot tell. Blocking.
    pub fn foreign(&self, b: &saman::Blocking, device: &str, own: &[i32]) -> Option<String> {
        let asked = saman::lock(&self.said).0;
        let _turn = self.looking.enter(b);
        {
            let said = saman::lock(&self.said);
            // a look begun after this call asked ended while it waited: its answer is as new as one of its own
            if let Some((n, d, o, r)) = &said.1
                && *n > asked
                && d == device
                && o.as_slice() == own
            {
                return r.clone();
            }
        }
        let n = {
            let mut said = saman::lock(&self.said);
            said.0 += 1;
            said.0
        };
        let r = self.look(b, device, own);
        saman::lock(&self.said).1 = Some((n, device.to_owned(), own.to_vec(), r.clone()));
        r
    }

    fn look(&self, b: &saman::Blocking, device: &str, own: &[i32]) -> Option<String> {
        let index: u32 = device
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .ok()?;
        if device.starts_with("CUDA") {
            return busy_reason(&busy_nvidia(&nvml()?.busy(index as usize), own));
        }
        let pdev = drm_pdev(b, index)?;
        let now = crate::clock::real_now();
        let after = read_clients(b);
        let mut last = saman::lock(&self.last);
        let reason = match last.as_ref() {
            Some(before) => busy_reason(&busy_clients(
                &before.clients,
                &after,
                now.saturating_duration_since(before.at),
                &pdev,
                own,
            )),
            None => None,
        };
        *last = Some(Sample {
            at: now,
            clients: after,
        });
        reason
    }
}

/// The PCI address of the INDEXth DRM GPU (by address), the order llama.cpp's AMD and Vulkan devices follow.
fn drm_pdev(b: &saman::Blocking, index: u32) -> Option<String> {
    let mut v: Vec<String> = eitri::fs::read_dir(
        b,
        std::path::Path::new(crate::platform::SYS).join("class/drm"),
    )
    .ok()?
    .flatten()
    .filter(|e| {
        let n = e.file_name();
        let n = n.to_string_lossy();
        n.starts_with("card") && !n.contains('-')
    })
    .filter_map(|e| eitri::fs::read_link(b, e.path().join("device")).ok())
    .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
    .collect();
    v.sort();
    v.into_iter().nth(index as usize)
}

/// Every DRM client of every process this user may read.
fn read_clients(b: &saman::Blocking) -> Vec<Client> {
    let mut out = Vec::new();
    let Ok(procs) = eitri::fs::read_dir(b, crate::platform::PROC) else {
        return out;
    };
    for p in procs.flatten() {
        let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        let name = eitri::fs::read_to_string(b, p.path().join("comm")).unwrap_or_default();
        let Ok(fds) = eitri::fs::read_dir(b, p.path().join("fdinfo")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(text) = eitri::fs::read_to_string(b, fd.path())
                && let Some(c) = parse_fdinfo(pid, name.trim(), &text)
            {
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_engine_looks_again_after_5_s_doubling_to_30_s() {
        let waits: Vec<u64> = (1..=6).map(|n| hold_wait(n).as_secs()).collect();
        assert_eq!(waits, [5, 10, 20, 30, 30, 30]);
        assert_eq!(hold_wait(0), HOLD_POLL, "no look yet: the first wait");
        assert_eq!(hold_wait(u32::MAX), HOLD_POLL_CAP, "no overflow");
    }

    fn fdinfo(id: u64, ns: u64) -> String {
        format!(
            "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t{id}\ndrm-pdev:\t0000:03:00.0\n\
             drm-engine-gfx:\t{ns} ns\ndrm-engine-compute:\t0 ns\n"
        )
    }

    #[test]
    fn a_busy_foreign_client_holds_and_an_idle_one_or_our_own_does_not_on_drm() {
        let c = |pid, name: &str, id, ns| parse_fdinfo(pid, name, &fdinfo(id, ns)).unwrap();
        let before = [
            c(10, "game", 1, 0),
            c(11, "kwin", 2, 0),
            c(12, "ours", 3, 0),
        ];
        let after = [
            c(10, "game", 1, 800_000_000),
            c(11, "kwin", 2, 20_000_000),
            c(12, "ours", 3, 900_000_000),
        ];
        let held = busy_clients(
            &before,
            &after,
            Duration::from_secs(1),
            "0000:03:00.0",
            &[12],
        );
        assert_eq!(held, ["game (pid 10)"]);
        let other = busy_clients(
            &before,
            &after,
            Duration::from_secs(1),
            "0000:09:00.0",
            &[12],
        );
        assert!(
            other.is_empty(),
            "another device's clients do not hold this one"
        );
    }

    #[test]
    fn a_busy_nvidia_process_holds_and_an_idle_one_or_our_own_does_not() {
        let p = |pid, name: &str, sm_percent| skynja::Busy {
            pid,
            name: name.into(),
            sm_percent,
        };
        let seen = [
            p(4242, "train.py", 87),
            p(900, "Xorg", 2),
            p(55, "ours", 60),
        ];
        assert_eq!(busy_nvidia(&seen, &[55]), ["train.py (pid 4242)"]);
    }

    /// A look at an NVIDIA card (its free memory, the processes that work on it) starts no process: it was two
    /// `nvidia-smi` runs per look, a CPU peak at each of the many looks of an index run (the user, 2026-12-12).
    #[test]
    fn a_look_at_a_cuda_device_starts_no_process() {
        saman::entry(|b| {
            let before = draugr::spawn::started();
            // what they answer depends on the host (no GPU: none); that they run no program does not
            std::hint::black_box(free_native(b, "CUDA0"));
            std::hint::black_box(Probe::new().foreign(b, "CUDA0", &[]));
            assert_eq!(
                draugr::spawn::started(),
                before,
                "a look runs no program (NVML is read in this process)"
            );
        })
        .unwrap();
    }

    #[test]
    fn video_memory_taken_since_the_start_holds() {
        // a drop of at least half the need (1000 of 2000) since the start holds; a smaller one, or no baseline, does not
        assert!(vram_taken(Some(5000), Some(4000), 2000).is_some());
        assert!(vram_taken(Some(5000), Some(4001), 2000).is_none());
        assert!(vram_taken(None, Some(10), 2000).is_none());
        assert!(vram_taken(Some(5000), None, 2000).is_none());
        // the engine's own memory is not "taken": free under the need with nothing lost since the start is fine
        assert!(vram_taken(Some(500), Some(500), 3000).is_none());
    }

    #[test]
    fn our_engines_memory_is_counted_while_they_live() {
        let d = Devices::default();
        let a = d.claim("TEST7", 300);
        let b = d.claim("TEST7", 200);
        assert_eq!(d.ours("TEST7"), 500);
        drop(a);
        assert_eq!(d.ours("TEST7"), 200);
        drop(b);
        assert_eq!(d.ours("TEST7"), 0);
    }
}
