//! The embedder line of the start page (docs/guide/projects.md, "The start page"): what the hub says its indexing engine
//! runs on, so that a window with no project still tells the user whether indexing is on the GPU. The truth is the hub's
//! (`status`, its `embedder` key); the editor reads it once each time the link becomes ready and keeps no copy but the
//! last answer ([`crate::frame::App`] holds it, and [`crate::frame::App::poll_hub_told`] is its one writer). The line never
//! says that indexing runs on the CPU when the hub did not say so: a machine with no GPU says that in the line.

use crate::link::{Link, Msg};
use runstav::methods::hub::{EmbedderState, EmbedderStatus, HubStatus};
use serde_json::json;
use std::time::Duration;

/// How long the hub has to answer the read.
const DEADLINE: Duration = Duration::from_secs(10);

/// The line the start page shows about the embedder: its words and its tone (`ok`, `warn` or `error`); empty when the hub
/// has not said (the link is down, or the answer has not come).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gpu {
    pub text: String,
    pub tone: String,
}

impl Gpu {
    /// The line for READ, the embedder the hub last said.
    pub fn of(read: Option<&EmbedderStatus>) -> Gpu {
        let Some(e) = read else {
            return Gpu::default();
        };
        // a name the engine made up for its device (`CUDA0`, `Vulkan0`) says nothing to the user; the card's own does
        let device = |verb: &str| match &e.device {
            Some(d) if d.kind == "gpu" && engine_id(&d.name) => format!("Indexing {verb} the GPU."),
            Some(d) if d.kind == "gpu" => format!("Indexing {verb} the GPU ({}).", d.name),
            Some(d) if engine_id(&d.name) => format!("Indexing {verb} the CPU: {}", d.why),
            Some(d) => format!("Indexing {verb} the CPU ({}): {}", d.name, d.why),
            None => format!("Indexing {verb} the engine's device."),
        };
        let (text, tone) = match (e.state, &e.fallback) {
            (_, Some(why)) => (
                format!("The GPU was lost: {why} Indexing runs on the CPU."),
                "warn",
            ),
            (EmbedderState::Running, None) => (device("runs on"), "ok"),
            (EmbedderState::Planned, None) => (device("will run on"), "ok"),
            (EmbedderState::Waiting, None) => (
                match &e.why {
                    Some(why) => format!("Indexing waits for its engine: {why}"),
                    None => "Indexing waits for its engine.".to_owned(),
                },
                "warn",
            ),
            (EmbedderState::None, None) => {
                // the hub's reason may say it already
                let why = e.why.as_deref().unwrap_or("the hub gave no reason.");
                let head = if why.starts_with("No GPU") {
                    why.to_owned()
                } else {
                    format!("No GPU for indexing: {why}")
                };
                (
                    format!("{head} Indexing is off; it never falls back to the CPU in silence."),
                    "error",
                )
            }
        };
        Gpu {
            text,
            tone: tone.to_owned(),
        }
    }
}

/// Whether NAME is an engine's own id of a device: letters, then a number, in one word.
fn engine_id(name: &str) -> bool {
    !name.contains(' ') && name.ends_with(|c: char| c.is_ascii_digit())
}

/// Read the hub's status once: the embedder it names comes back as a [`Msg::Embedder`]. Nothing here waits.
pub fn read(link: &Link) {
    let call = link
        .hub()
        .call::<_, HubStatus>("status", &json!({}), DEADLINE);
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:embedder-read", async move {
        match call.await {
            Ok(s) => link.tell(Msg::Embedder(Box::new(s.embedder))),
            Err(e) => tracing::warn!("the hub's status was not read: {e}"),
        }
    })
    .detach("a read ends with the hub's answer");
}
