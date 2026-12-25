//! The settings that the queue and the registry read, taken whole from one view of the hub's: a view that does not give
//! each of them is not taken, so none becomes a default with no word.

use super::compose::Views;
use hattr::reads::Reads;
use leidangr::runners::job::retention::Bounds;
use serde_json::Value;

/// One reading of the settings.
#[derive(Clone)]
pub(super) struct QueueSettings {
    pub(super) wait_limit: u64,
    pub(super) quiet_minutes: u64,
    pub(super) manifests_per_key: u64,
    pub(super) sizing: Value,
    pub(super) retention: Bounds,
    pub(super) job_memory: String,
    pub(super) image: Option<String>,
    /// Each toolchain that any project names.
    pub(super) mac_toolchains: Vec<String>,
}

impl QueueSettings {
    pub(super) fn read(views: &Views) -> villa::Result<QueueSettings> {
        let number = |name: &str| {
            views
                .read(name)?
                .as_u64()
                .ok_or_else(|| not(name, "a number"))
        };
        let text = |name: &str| match views.read(name)? {
            Value::String(text) => Ok(text),
            _ => Err(not(name, "a text")),
        };
        let mut mac_toolchains = Vec::new();
        for value in views.view()?.values_everywhere("runners.mac-toolchains")? {
            let named: Vec<String> = serde_json::from_value(value)
                .map_err(|_| not("runners.mac-toolchains", "a list of names"))?;
            mac_toolchains.extend(named);
        }
        mac_toolchains.sort();
        mac_toolchains.dedup();
        Ok(QueueSettings {
            wait_limit: number("jobs.wait-limit")?,
            quiet_minutes: number("jobs.quiet-minutes")?,
            manifests_per_key: number("jobs.manifests-per-key")?,
            sizing: views.read("jobs.sizing")?,
            retention: Bounds {
                ended_days: number("jobs.ended-days")?,
                outbox_days: number("retention.outbox-days")?,
                req_days: number("retention.req-days")?,
                job_check_days: number("retention.job-check-days")?,
                disk_evictions_days: number("retention.disk-evictions-days")?,
                disk_evictions_rows: number("retention.disk-evictions-rows")?,
                graph_event_days: number("retention.graph-event-days")?,
            },
            job_memory: text("agents.job-memory")?,
            image: match views.read("runners.image")? {
                Value::Null => None,
                Value::String(image) => Some(image).filter(|s| !s.is_empty()),
                _ => return Err(not("runners.image", "a text")),
            },
            mac_toolchains,
        })
    }
}

fn not(name: &str, what: &str) -> villa::Error {
    villa::Error::invalid(format!("the setting {name} is not {what}"))
}
