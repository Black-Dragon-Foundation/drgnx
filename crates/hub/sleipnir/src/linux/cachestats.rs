//! A compiler cache's hits and misses for one job (`docs/develop/sleipnir.md`, "Cache hits"). The job's pack names a
//! `stats` command for the cache and a reader for its output (`vordr::jobs::STATS_READERS` holds the same list as
//! [`READERS`]; a hub row keeps the two equal). The runner runs that command in the job's own container, after the job's
//! own command, because the tool keeps its counts in its server process: they are gone when the container is. The command's
//! output goes to a file of the attempt, which job-exec reads into `result.json` once the job has ended. The stats never
//! change the job's verdict: their exit is not the job's exit, and a missing or unreadable file is no stats. Pure but the
//! file read.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The readers a cache's `stats` may name.
pub const READERS: [&str; 1] = ["sccache-json"];

/// The stats file's name, in the attempt's own folder.
pub const FILE: &str = "cache-stats.json";

/// Where the job's container sees the folder of [`FILE`].
pub const INSIDE: &str = "/drgnx-stats";

/// How long the stats command may run, seconds, where the image has `timeout`.
pub const TIME_BOX_S: u64 = 10;

/// What the compiler cache did for one job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
    /// The compilations the cache answered.
    pub hits: u64,
    /// The compilations it did not have.
    pub misses: u64,
}

/// The stats file of an attempt and the reader of its text: what job-exec reads once the job has ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsFile {
    pub file: PathBuf,
    pub reader: String,
}

/// The stats the reader READER makes of TEXT; none when it is not a reader's own output.
pub fn read(_reader: &str, _text: &str) -> Option<CacheStats> {
    None
}

/// The stats of FILE: none when the stats command wrote nothing readable, or the job used no cache (no hit and no miss).
pub fn of_file(_f: &StatsFile) -> Option<CacheStats> {
    None
}

/// ARGV behind the stats command STATS: the job's own command runs first and its exit is the exit of the whole; then
/// STATS runs (where the image has `timeout`, for [`TIME_BOX_S`] seconds) with its output in DEST, and a failed run leaves
/// no file. Its error output is dropped.
pub fn wrap_argv(_stats: &[String], _dest: &str, argv: Vec<String>) -> Vec<String> {
    argv
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

    const SCCACHE: &str = include_str!("cachestats/sccache-0.19.0.json");

    /// ARGV run to its end: how it ended.
    fn run(argv: &[String]) -> std::process::ExitStatus {
        let rest: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        let spec = crate::tool::spec(Path::new(&argv[0]), &rest, &[]);
        draugr::run(spec, Duration::from_secs(30))
            .expect("the command runs")
            .status
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    /// [D] pure: the reader of the pinned sccache's `--show-stats --stats-format json` sums its per-language counts; text
    /// that is not that output, or an unknown reader, gives none
    #[test]
    fn sccache_json_gives_hits_and_misses() {
        assert_eq!(
            read("sccache-json", SCCACHE),
            Some(CacheStats {
                hits: 812,
                misses: 40
            })
        );
        assert_eq!(read("sccache-json", "not json"), None);
        assert_eq!(read("sccache-json", "{\"stats\": {}}"), None);
        assert_eq!(read("no-such-reader", SCCACHE), None);
    }

    /// [D] the job's exit is the exit of the wrapped command, whatever the stats command does: a stats command that
    /// prints leaves its file; one that exits 1 leaves none
    #[test]
    fn a_stats_failure_never_changes_the_verdict() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join(FILE).display().to_string();
        let job = words(&["sh", "-c", "exit 3"]);

        // the stats command prints: the job's exit stands, and the file reads as the fixture's counts
        let printed = d.path().join("printed.json");
        eitri::fs::write(&printed, SCCACHE).unwrap();
        let ok = wrap_argv(
            &words(&["cat", &printed.display().to_string()]),
            &dest,
            job.clone(),
        );
        assert_ne!(ok, job, "the command is wrapped");
        assert_eq!(run(&ok).code(), Some(3), "the job's own exit");
        let f = StatsFile {
            file: d.path().join(FILE),
            reader: "sccache-json".into(),
        };
        assert_eq!(
            of_file(&f),
            Some(CacheStats {
                hits: 812,
                misses: 40
            })
        );

        // the stats command fails: the job's exit stands, and there is no stats file
        std::fs::remove_file(&f.file).unwrap();
        let bad = wrap_argv(&words(&["sh", "-c", "echo half; exit 1"]), &dest, job);
        assert_eq!(
            run(&bad).code(),
            Some(3),
            "the job's own exit, whatever the stats"
        );
        assert_eq!(of_file(&f), None);
        assert!(!f.file.exists(), "a failed stats command leaves no file");
    }
}
