//! The retention settings (hub supervisor design, "S4"): how long, and how many, of the rows of each table that grows
//! the hub keeps. One key each, in days or in rows, at least 1; the shipped values are in `settings/defaults.toml`. Each
//! owner of a store reads its own keys at each run (`norn::write::retention`, `leidangr::runners::job::retention`,
//! `vitni::retention`); this module only names them and holds their values.
//!
//! A bound never protects a row that is still needed: pending outbox rows, requests inside the retry horizon, events at
//! or above the oldest live cursor, the graph's state before the cut, and open checks stay whatever the key says (the
//! owner's module holds each rule).

/// The values of the retention keys. The default is the shipped values (`settings/defaults.toml`), never zeros: a hub
/// that has read no settings yet must not prune with bounds of 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    /// `retention.outbox-days`
    pub outbox_days: u64,
    /// `retention.req-days`
    pub req_days: u64,
    /// `jobs.ended-days`
    pub jobs_ended_days: u64,
    /// `retention.job-check-days`
    pub job_check_days: u64,
    /// `retention.disk-evictions-days`
    pub disk_evictions_days: u64,
    /// `retention.disk-evictions-rows`
    pub disk_evictions_rows: u64,
    /// `retention.graph-event-days`
    pub graph_event_days: u64,
    /// `retention.event-days`
    pub event_days: u64,
    /// `retention.event-rows`
    pub event_rows: u64,
    /// `retention.step-detail-days`
    pub step_detail_days: u64,
    /// `retention.step-days`
    pub step_days: u64,
    /// `retention.spend-days`
    pub spend_days: u64,
    /// `retention.message-days`
    pub message_days: u64,
    /// `retention.answer-days`
    pub answer_days: u64,
}

impl Default for Retention {
    fn default() -> Retention {
        Retention {
            outbox_days: 7,
            req_days: 7,
            jobs_ended_days: 7,
            job_check_days: 7,
            disk_evictions_days: 30,
            disk_evictions_rows: 50_000,
            graph_event_days: 14,
            event_days: 30,
            event_rows: 100_000,
            step_detail_days: 90,
            step_days: 180,
            spend_days: 90,
            message_days: 180,
            answer_days: 30,
        }
    }
}

/// The keys and what each is, in the order of the guide.
pub const KEYS: &[(&str, &str)] = &[
    (
        "retention.outbox-days",
        "Days an acknowledged or lost outbox row is kept (a pending row never goes).",
    ),
    (
        "retention.req-days",
        "Days the outcome of a command is kept for a replay (at least the clients' retry horizon).",
    ),
    (
        "jobs.ended-days",
        "Days an ended job, with its history, is kept.",
    ),
    (
        "retention.job-check-days",
        "Days an ended check is kept (an open check never goes).",
    ),
    (
        "retention.disk-evictions-days",
        "Days a record of a removal on a runner's disk is kept.",
    ),
    (
        "retention.disk-evictions-rows",
        "The most removal records kept; the oldest go first.",
    ),
    (
        "retention.graph-event-days",
        "Days the resource graph's events are kept (the state before the cut is kept too).",
    ),
    (
        "retention.event-days",
        "Days an event of the work log is kept (questions, answers and decisions never go).",
    ),
    (
        "retention.event-rows",
        "The most events of the work log kept; the oldest unprotected go first.",
    ),
    (
        "retention.step-detail-days",
        "Days the detail of a step of an ended session is kept.",
    ),
    (
        "retention.step-days",
        "Days a step of an ended session is kept (a step a history operation names stays).",
    ),
    (
        "retention.spend-days",
        "Days a spend row is kept as it is; older rows are summed into one row per day, job, task, agent and model.",
    ),
    (
        "retention.message-days",
        "Days a sent message stays in the store; older ones are appended to a monthly archive file first.",
    ),
    (
        "retention.answer-days",
        "Days an answered permission question keeps its command, for the counts of a project's rules (30 or more).",
    ),
];

/// Whether NAME is a retention key.
pub fn is_key(name: &str) -> bool {
    KEYS.iter().any(|(k, _)| *k == name)
}

/// The value of key NAME in R.
pub fn get(name: &str, r: &Retention) -> Option<u64> {
    Some(match name {
        "retention.outbox-days" => r.outbox_days,
        "retention.req-days" => r.req_days,
        "jobs.ended-days" => r.jobs_ended_days,
        "retention.job-check-days" => r.job_check_days,
        "retention.disk-evictions-days" => r.disk_evictions_days,
        "retention.disk-evictions-rows" => r.disk_evictions_rows,
        "retention.graph-event-days" => r.graph_event_days,
        "retention.event-days" => r.event_days,
        "retention.event-rows" => r.event_rows,
        "retention.step-detail-days" => r.step_detail_days,
        "retention.step-days" => r.step_days,
        "retention.spend-days" => r.spend_days,
        "retention.message-days" => r.message_days,
        "retention.answer-days" => r.answer_days,
        _ => return None,
    })
}

/// Key NAME of R is N now; false for a name that is not a retention key.
pub fn set(name: &str, n: u64, r: &mut Retention) -> bool {
    let slot = match name {
        "retention.outbox-days" => &mut r.outbox_days,
        "retention.req-days" => &mut r.req_days,
        "jobs.ended-days" => &mut r.jobs_ended_days,
        "retention.job-check-days" => &mut r.job_check_days,
        "retention.disk-evictions-days" => &mut r.disk_evictions_days,
        "retention.disk-evictions-rows" => &mut r.disk_evictions_rows,
        "retention.graph-event-days" => &mut r.graph_event_days,
        "retention.event-days" => &mut r.event_days,
        "retention.event-rows" => &mut r.event_rows,
        "retention.step-detail-days" => &mut r.step_detail_days,
        "retention.step-days" => &mut r.step_days,
        "retention.spend-days" => &mut r.spend_days,
        "retention.message-days" => &mut r.message_days,
        "retention.answer-days" => &mut r.answer_days,
        _ => return false,
    };
    *slot = n;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // [D] pure: every bound is a runtime setting with a shipped value, read and shown by its key, refused at 0, and one
    // a repository's file may not set
    #[test]
    fn the_bounds_are_settings() {
        let shipped = crate::defaults();
        assert!(shipped.problems.is_empty(), "{:?}", shipped.problems);
        assert_eq!(
            shipped.values.retention,
            Retention::default(),
            "defaults.toml says the values the code falls back to"
        );
        let denied: Vec<&str> = crate::trust::denied_keys().collect();
        for (key, _doc) in KEYS {
            assert!(
                crate::RUNTIME.iter().any(|s| s.name == *key),
                "{key} is a runtime setting"
            );
            assert!(
                denied.contains(key),
                "{key} is no setting of a repository's file"
            );
            let mut v = crate::RuntimeValues::default();
            crate::overrides::from_json(key, &json!(5), &mut v).unwrap();
            assert_eq!(get(key, &v.retention), Some(5), "{key} is read");
            assert_eq!(
                crate::overrides::to_json(key, &v),
                Some(json!(5)),
                "{key} is shown"
            );
            assert!(
                crate::overrides::from_json(key, &json!(0), &mut v).is_err(),
                "{key} of 0 would keep nothing"
            );
        }
    }
}
