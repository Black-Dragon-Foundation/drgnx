//! The run's rows, several at a time. A row starts its own hub in its own roots under `/tmp`, on ports that the system
//! gives, and it waits most of its time, so rows can share a machine. A row that measures or that needs the machine's own
//! state (`ALONE`) runs with no other row beside it, after the rest.

use crate::exec::{self, Config};
use crate::scenario::Scenario;
use crate::watchdog::{self, Note, Watch};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// The tags of the rows that run alone: a measured time, the machine's containers, another user's rights.
const ALONE: [&str; 3] = ["perf", "podman", "sudo"];

/// What one row gave.
pub struct Ran {
    pub name: String,
    pub pending: Option<String>,
    pub ran: Result<(), String>,
    pub ms: f64,
    /// Its `measure` results: (name, milliseconds of each repeat).
    pub perf: Vec<(String, Vec<f64>)>,
}

/// Runs ROWS, AT_ONCE at a time, and gives each to TELL when it ends. Err: a thread or a watchdog did not start.
pub fn run(
    b: &saman::Blocking,
    cfg: &Config,
    rows: Vec<Scenario>,
    at_once: usize,
    mut tell: impl FnMut(Ran),
) -> villa::Result<()> {
    let (alone, shared): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|s| s.requires.iter().any(|t| ALONE.contains(&t.as_str())));
    for (rows, threads) in [(shared, at_once), (alone, 1)] {
        let threads = threads.min(rows.len());
        let queue = Arc::new(Mutex::new(VecDeque::from(rows)));
        let (tx, rx) = mpsc::channel();
        let mut running = Vec::new();
        for _ in 0..threads {
            let (queue, tx) = (queue.clone(), tx.clone());
            let watch = watch()?;
            let cfg = Config {
                watch: Some(watch.clone()),
                ..cfg.clone()
            };
            running.push(saman::spawn_thread("domr-rows", move |b| {
                while let Some(s) = next(&queue) {
                    if tx.send(row(b, &cfg, &watch, &s)).is_err() {
                        return;
                    }
                }
            })?);
        }
        drop(tx);
        // the channel ends when every thread has: each one holds a sender
        while let Ok(ran) = saman::recv(b, &rx) {
            tell(ran);
        }
        for thread in running {
            // a harness that broke must not read as a run that passed
            if let Err(panic) = saman::join(b, thread) {
                std::panic::resume_unwind(panic);
            }
        }
    }
    Ok(())
}

/// The next row to run: the guard goes before the row starts.
fn next(queue: &Mutex<VecDeque<Scenario>>) -> Option<Scenario> {
    saman::lock(queue).pop_front()
}

/// A watchdog for one thread's rows. A row past its bound is named and ends the run: the rows after it would run on a
/// machine it still holds.
fn watch() -> villa::Result<Watch> {
    watchdog::spawn(|b, line| {
        annall::out_line(&line);
        annall::end(b, 1)
    })
}

fn row(b: &saman::Blocking, cfg: &Config, watch: &Watch, s: &Scenario) -> Ran {
    let began = stund::Instant::now();
    // a watchdog that ended (it ends the run) hears nothing more
    drop(watch.send(Note::Row {
        name: s.name.clone(),
        bound: Duration::from_secs(s.bound_s),
    }));
    let mut perf = Vec::new();
    let ran = exec::run_scenario(b, cfg, s, &mut perf);
    drop(watch.send(Note::Done));
    Ran {
        name: s.name.clone(),
        pending: s.pending.clone(),
        ran,
        ms: began.elapsed().as_secs_f64() * 1000.0,
        perf,
    }
}
