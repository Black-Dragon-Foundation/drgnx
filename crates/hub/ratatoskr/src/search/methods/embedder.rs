//! `status.embedder`: the embedder with no project open, from the worker's facts or from the plan.

use super::Hub;
use muninn::host::Host;
use runstav::methods::hub::{EmbedderState, EmbedderStatus};
use runstav::methods::search as w;
use serde_json::Value;

impl Hub {
    /// `status.embedder`: the built-in worker's device when it has said ready (the facts `search/status` reads), else
    /// the plan from what decides it (`embedder_plan`: the machine's GPU, `search.no-gpu`, the engine's consent and
    /// install row), `running` once the engine's pool is up. None only before the machine's GPUs are read. The reads
    /// are async (the install row), so only the async `status` fills it.
    pub async fn embedder(&self, host: &dyn Host) -> Option<EmbedderStatus> {
        let s = self.search.get()?;
        if let Some(e) = s.worker_facts().and_then(|f| embedder_of(&f)) {
            return Some(e);
        }
        if !s.machine_read() {
            return None;
        }
        let no_gpu = super::super::engine_setup::EngineSettings::from_values(
            &host.settings().current().loaded.values,
        )
        .cfg
        .no_gpu;
        let gguf = hrafn_embed::default_gguf();
        let consented = match self.dirs() {
            Ok(d) => super::super::stored_engine_consent(&d.kept)
                .await
                .is_some_and(|c| c.model == gguf.id),
            Err(_) => false,
        };
        let installed = consented && s.engine_ready().await.is_some();
        let plan =
            super::super::engine_pick::embedder_plan(s.planned_gpu().as_ref(), no_gpu, installed);
        Some(embedder_of_plan(plan, s.engine_up()))
    }
}

pub(super) fn text_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

/// The device the worker said it runs on (its `ready` line): the one reading of it, for `search/status` and `status`.
pub(super) fn device_of(f: &muninn::search::worker::WorkerFacts) -> Option<w::Device> {
    f.ready.as_ref().map(|r| w::Device {
        kind: text_of(r, "device").unwrap_or_default(),
        name: text_of(r, "name").unwrap_or_default(),
        why: text_of(r, "why").unwrap_or_default(),
    })
}

/// `status.embedder` of a built-in worker: its device and its CPU-path reason, from the worker's facts; none until the
/// worker has said `ready`. The device is a fact then (`running`).
pub fn embedder_of(f: &muninn::search::worker::WorkerFacts) -> Option<EmbedderStatus> {
    Some(EmbedderStatus {
        state: EmbedderState::Running,
        device: Some(device_of(f)?),
        why: None,
        fallback: f.fallback.as_ref().and_then(|v| text_of(v, "reason")),
    })
}

/// `status.embedder` from the plan: `none` and `waiting` carry their `why`; a planned device is `running` once the
/// engine's pool is UP (a plan that waits is never up).
pub fn embedder_of_plan(
    plan: crate::search::engine_pick::EmbedderPlan,
    up: bool,
) -> EmbedderStatus {
    use crate::search::engine_pick::EmbedderPlan as P;
    use EmbedderState as S;
    let (state, device, why) = match plan {
        P::None { why } => (S::None, None, Some(why)),
        P::Waiting { why } => (S::Waiting, None, Some(why)),
        P::Planned { kind, name, why } => (
            if up { S::Running } else { S::Planned },
            Some(w::Device {
                kind: kind.into(),
                name,
                why,
            }),
            None,
        ),
    };
    EmbedderStatus {
        state,
        device,
        why,
        fallback: None,
    }
}
