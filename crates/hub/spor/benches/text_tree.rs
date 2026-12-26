//! The text-tree benchmark: `cargo bench -p spor --bench text_tree -- ROW` runs one row of
//! `text_tree/rows.rs` at full size and prints its numbers. ROW is `memory`, `memory-grow`, `far-edit`, `open`, `regex`,
//! `merge`, `merge-same` or `display`. A memory number needs a fresh process, so each row is one run of the program. The job pack's `bench-text`
//! stage runs them all on the timing lane.

use std::path::Path;
use std::process::ExitCode;

#[path = "text_tree/rows.rs"]
mod rows;

use rows::{Line, Sizes};

/// The threads of the pool under every row: fixed, so that two trees are measured with the same number on any machine.
const THREADS: usize = 4;

/// The sizes of the targets, and the repeats of each row: the same for every tree.
const FULL: Sizes = Sizes {
    memory_text: 100_000_000,
    memory_edits: 1_000_000,
    far_file: 2 << 30,
    far_edits: 1_000,
    far_runs: 5,
    open_runs: 15,
    index_runs: 5,
    regex_file: 1 << 30,
    regex_edits: 1_000,
    regex_runs: 7,
    merge_runs: 15,
    writer_events: 36_000,
    display_lines: 1_000_000,
    display_keys: 200,
    display_fulls: 5,
};

fn main() -> ExitCode {
    saman::entry(run).unwrap_or_else(|e| fail(&e.to_string()))
}

fn run(token: &saman::Blocking) -> ExitCode {
    match scene(token) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e.to_string()),
    }
}

fn scene(token: &saman::Blocking) -> villa::Result<()> {
    // cargo passes `--bench`; the row is the first other word
    let row = std::env::args()
        .skip(1)
        .find(|a| !a.starts_with('-'))
        .ok_or_else(|| villa::Error::invalid("name a row"))?;
    // the folder cargo makes for a benchmark's files, under the target folder
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    rayon::ThreadPoolBuilder::new()
        .num_threads(THREADS)
        .build_global()
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    let lines: Vec<Line> = match row.as_str() {
        "memory" => rows::memory(&FULL)?,
        "memory-grow" => rows::memory_grow(&FULL)?,
        "far-edit" => rows::far_edit(token, dir, &FULL)?,
        "open" => rows::open_and_index(token, dir, &FULL)?,
        "regex" => rows::regex(token, dir, &FULL)?,
        "merge" => rows::merge(&FULL)?,
        "merge-same" => rows::merge_same(&FULL)?,
        "display" => rows::display(&FULL)?,
        other => return Err(villa::Error::invalid(format!("no row `{other}`"))),
    };
    annall::cli_out(&format!(
        "@@row {row}: {THREADS} threads, on cores {}",
        cores()?
    ))?;
    for line in lines {
        annall::cli_out(&line.text())?;
    }
    Ok(())
}

/// The cores this process may run on.
fn cores() -> villa::Result<String> {
    let path = format!("/proc/{}/status", std::process::id());
    let status = eitri::read_under_string(Path::new("/proc"), Path::new(&path), 1 << 20)?;
    Ok(status
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
        .map_or("unknown", str::trim)
        .to_string())
}

fn fail(why: &str) -> ExitCode {
    if annall::cli_err(why).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::from(1)
}
