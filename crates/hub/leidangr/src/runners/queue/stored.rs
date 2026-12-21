//! A row of `rq_history` as the table holds it, and the history row it makes (the owner of the table's column list is
//! [`super::kept`] for the read and `Queue::learn` for the write).

use forseti::HistRow;

/// A row of `rq_history` as the table holds it.
pub(super) struct StoredRun {
    pub(super) key: String,
    pub(super) machine: String,
    pub(super) warm: bool,
    pub(super) wall: f64,
    pub(super) cpu: f64,
    pub(super) peak: Option<i64>,
    pub(super) verdict: String,
    pub(super) at: f64,
    pub(super) io_mib: i64,
    pub(super) censored_mem: bool,
    pub(super) cap_mib: Option<i64>,
    pub(super) reserve_mib: Option<i64>,
    pub(super) cores: Option<i64>,
    pub(super) jobs: i64,
    pub(super) reuse: String,
    pub(super) predicted: Option<String>,
    pub(super) warm_figure_mib: i64,
    pub(super) censored_cpu: bool,
    pub(super) units: String,
    /// What `peak` counts (`forseti::history::MEM_BASIS`); 0: a row of the older definition, the page cache included.
    pub(super) mem_basis: i64,
    /// The most compilers the run ran at one look (`forseti::RowSizing::peak_par`); 0: none was measured.
    pub(super) peak_par: i64,
    /// The most jobserver tokens the run's pool held (`forseti::RowSizing::tokens`); 0: none was recorded.
    pub(super) tokens_max: i64,
}

impl StoredRun {
    /// The row the table holds; none when its verdict is not one this build knows.
    pub(super) fn row(self) -> Option<HistRow> {
        Some(HistRow {
            key: self.key,
            machine: self.machine,
            grant: forseti::Grant {
                cores: self.cores.unwrap_or(0).max(0) as u32,
                mem_cap_mib: self.cap_mib.unwrap_or(0).max(0) as u64,
                reserve_mib: self.reserve_mib.unwrap_or(0).max(0) as u64,
            },
            wall_s: self.wall,
            cpu_s: self.cpu,
            mem_peak_mib: self.peak.unwrap_or(0).max(0) as u64,
            verdict: serde_json::from_str(&self.verdict).ok()?,
            disturbed: false,
            at: self.at.max(0.0) as u64,
            warm: self.warm,
            disk_gib: None,
            io_mib: self.io_mib.max(0) as u64,
            sz: forseti::RowSizing {
                mem_basis: self.mem_basis.max(0) as u32,
                censored_mem: self.censored_mem,
                jobs: self.jobs.max(0) as u32,
                reuse: forseti::history::Reuse::from_word(&self.reuse),
                predicted: self.predicted.as_deref().and_then(|p| match p {
                    "cold" => Some(forseti::Predicted::Cold),
                    "warm" => Some(forseti::Predicted::Warm),
                    _ => None,
                }),
                warm_figure_mib: self.warm_figure_mib.max(0) as u64,
                censored_cpu: self.censored_cpu,
                units: serde_json::from_str(&self.units).unwrap_or_default(),
                peak_par: self.peak_par.max(0) as u32,
                tokens: self.tokens_max.max(0) as u32,
            },
        })
    }
}
