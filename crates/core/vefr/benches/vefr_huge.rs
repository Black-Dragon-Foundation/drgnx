//! The measured scene `vefr_huge` (recorded, not a bar): open a 1 GiB file as a mapped buffer, make 10,000 edits, and
//! record the open's time, the edits' time and the process's proportional memory. The report is a `vag::Report`
//! (`--out PATH`, else `target/vag/vefr_huge.json`). The big file goes under `target/`, and is removed at the end.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use vefr::{Buffer, Edit, Stamp, WriterKey};

const GIB: usize = 1 << 30;
const EDITS: usize = 10_000;

fn pss_bytes(b: &saman::Blocking) -> f64 {
    let rollup = format!("/proc/{}/smaps_rollup", std::process::id());
    let s = eitri::read_under_string(b, Path::new("/proc"), Path::new(&rollup), 1 << 20)
        .unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix("Pss:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
        .map_or(0.0, |kb| kb * 1024.0)
}

fn main() -> ExitCode {
    saman::entry(scene).unwrap_or_else(|e| fail(e.to_string()))
}

/// The scene, measured and removed, on the main thread, which holds the blocking token TOKEN.
fn scene(token: &saman::Blocking) -> ExitCode {
    let dir = std::env::current_dir().unwrap_or_default().join("target");
    let path = dir.join("vefr_huge.txt");
    let mut f = match eitri::create_exclusive(token, &path, 0o600) {
        Ok(f) => f,
        Err(e) => {
            return fail(format!("cannot make {}: {e}", path.display()));
        }
    };
    let line = "a line of the huge file, with some text in it to read\n".repeat(1 << 10);
    for _ in 0..GIB / line.len() {
        if let Err(e) = f.write_all(line.as_bytes()) {
            return fail(format!("cannot write the file: {e}"));
        }
    }
    drop(f);

    let t0 = stund::real::Instant::now();
    let mut b = match Buffer::open_mapped(token, &path) {
        Ok(b) => b,
        Err(e) => return fail(format!("cannot map the file: {e}")),
    };
    let open_s = t0.elapsed().as_secs_f64();
    let len = b.len_chars();
    let t1 = stund::real::Instant::now();
    for i in 0..EDITS {
        let at = (i * 104_729) % len;
        let e = Edit {
            at,
            del: 0,
            ins: "x".into(),
        };
        let s = Stamp {
            writer: WriterKey([1; 16]),
            seq: i as u64,
        };
        if let Err(e) = b.apply(e, s) {
            return fail(format!("an edit failed: {e}"));
        }
    }
    let edits_s = t1.elapsed().as_secs_f64();

    let mut metrics = BTreeMap::new();
    metrics.insert("open_s".to_string(), open_s);
    metrics.insert("edits_10k_s".to_string(), edits_s);
    metrics.insert("pss_bytes".to_string(), pss_bytes(token));
    let report = vag::Report {
        name: "vefr_huge".into(),
        commit: std::env::var("DRGNX_COMMIT").unwrap_or_else(|_| "unknown".into()),
        machine: std::env::var("DRGNX_MACHINE").unwrap_or_else(|_| "unknown".into()),
        metrics,
    };
    let out = std::env::args()
        .skip_while(|a| a != "--out")
        .nth(1)
        .unwrap_or_else(|| "target/vag/vefr_huge.json".into());
    let wrote = report.write_json(token, &out);
    drop(b);
    // the big file is ours: removed beneath its folder, through eitri
    let removed = eitri::open_path(token, &dir, eitri::Kind::Dir).and_then(|d| {
        eitri::remove_beneath(
            token,
            std::os::fd::AsFd::as_fd(&d.fd),
            Path::new("vefr_huge.txt"),
        )
    });
    if let Err(e) = removed {
        return fail(format!("cannot remove the big file: {e}"));
    }
    match wrote {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(format!("cannot write {out}: {e}")),
    }
}

fn fail(why: String) -> ExitCode {
    if annall::cli_err(&why).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::from(1)
}
