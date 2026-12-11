//! The measured scene `history_open` (recorded, not a bar): a saved 100 MB document with 200,000 events of history,
//! opened plain and through the log, five reps in alternating order. The report is a `vag::Report` (`--out PATH`, else
//! `target/vag/history_open.json`). The scene's files go under `target/` and are removed at the end.

#[path = "../tests/scene/mod.rs"]
mod scene;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    saman::entry(scene_run).unwrap_or_else(|e| fail(e.to_string()))
}

/// The scene, measured and removed, on the main thread, which holds the blocking token B.
fn scene_run(b: &saman::Blocking) -> ExitCode {
    let dir = std::env::current_dir()
        .unwrap_or_default()
        .join("target")
        .join("history_open_scene");
    if let Err(e) = eitri::fs::create_dir_all(b, &dir) {
        return fail(format!("cannot make {}: {e}", dir.display()));
    }
    let result = run(b, &dir);
    let removed = eitri::open_path(b, &dir, eitri::Kind::Dir).and_then(|d| {
        let fd = std::os::fd::AsFd::as_fd(&d.fd);
        eitri::remove_beneath(b, fd, Path::new("doc.txt"))?;
        eitri::remove_beneath(b, fd, Path::new("s.seg"))
    });
    if let Err(e) = removed {
        return fail(format!("cannot remove the scene: {e}"));
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => fail(why),
    }
}

fn run(b: &saman::Blocking, dir: &Path) -> Result<(), String> {
    let s = scene::prepare(b, dir, 100 << 20, 200_000).map_err(|e| e.to_string())?;
    let mut worst = 0.0f64;
    let mut sum_plain = 0.0;
    let mut sum_logged = 0.0;
    let t0 = stund::real::Instant::now();
    let now = move || t0.elapsed().as_secs_f64();
    for rep in 0..5 {
        let (plain, logged) = scene::rep(b, &s, rep, &now).map_err(|e| e.to_string())?;
        worst = worst.max(logged - plain);
        sum_plain += plain;
        sum_logged += logged;
    }
    let mut metrics = BTreeMap::new();
    metrics.insert("open_plain_mean_s".to_string(), sum_plain / 5.0);
    metrics.insert("open_logged_mean_s".to_string(), sum_logged / 5.0);
    metrics.insert("overhead_max_s".to_string(), worst);
    let report = vag::Report {
        name: "history_open".into(),
        commit: std::env::var("DRGNX_COMMIT").unwrap_or_else(|_| "unknown".into()),
        machine: std::env::var("DRGNX_MACHINE").unwrap_or_else(|_| "unknown".into()),
        metrics,
    };
    let out = std::env::args()
        .skip_while(|a| a != "--out")
        .nth(1)
        .unwrap_or_else(|| "target/vag/history_open.json".into());
    report
        .write_json(b, &out)
        .map_err(|e| format!("cannot write {out}: {e}"))
}

fn fail(why: String) -> ExitCode {
    if annall::cli_err(&why).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::from(1)
}
