//! The render plan's first-start calibration (spec §14.4): `glitnir::plan::calibrate` on a one-worker pool, five
//! times, each from a cold pool. The slowest run is held to the 5 ms budget; a timing bound runs here, on a quiet
//! machine, never in a test under load.

use std::process::ExitCode;
use std::time::Duration;

const RUNS: usize = 5;
const BUDGET: Duration = Duration::from_millis(5);

fn main() -> ExitCode {
    let mut took = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let pool = saman::Executor::new(1).expect("the work pool");
        let t0 = stund::Instant::now();
        let m = glitnir::plan::calibrate(&pool, BUDGET);
        took.push(t0.elapsed().as_secs_f64() * 1e3);
        assert!(
            m.a > 0.0 && m.b > 0.0 && m.c > 0.0,
            "a term was not measured"
        );
    }
    let worst = took.iter().copied().fold(0.0, f64::max);
    let mean = took.iter().sum::<f64>() / RUNS as f64;
    let bar = BUDGET.as_secs_f64() * 1e3;
    let ok = worst <= bar;
    let args: Vec<String> = std::env::args().collect();
    let out = args
        .iter()
        .position(|a| a == "--out")
        .and_then(|i| args.get(i + 1).cloned())
        .unwrap_or_else(|| "target/vag/plan_calibrate.json".into());
    let report = vag::Report {
        name: "plan_calibrate".into(),
        commit: std::env::var("DRGNX_COMMIT").unwrap_or_else(|_| "unknown".into()),
        machine: std::env::var("DRGNX_MACHINE").unwrap_or_else(|_| "unknown".into()),
        metrics: [
            ("calibrate_ms_worst".to_string(), worst),
            ("calibrate_ms_mean".to_string(), mean),
        ]
        .into(),
    };
    let mut lines = vec![
        format!(
            "plan_calibrate: calibrate_ms_worst = {worst:.3} (bar <= {bar}) {}",
            if ok { "ok" } else { "MISSED" }
        ),
        format!("plan_calibrate: calibrate_ms_mean = {mean:.3}"),
    ];
    // the bench's own thread, which no runtime owns: the folder and the write take the blocking token
    let written = saman::entry(|b| {
        std::path::Path::new(&out)
            .parent()
            .map_or(Ok(()), |p| eitri::fs::create_dir_all(b, p))
            .is_ok()
            && report.write_json(b, &out).is_ok()
    })
    .unwrap_or(false);
    if !written {
        lines.push(format!("plan_calibrate: cannot write {out}"));
    }
    for l in &lines {
        if annall::cli_err(l).is_err() {
            break;
        }
    }
    if ok && written {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
