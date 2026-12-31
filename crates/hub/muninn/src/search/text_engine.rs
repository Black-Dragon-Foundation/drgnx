//! The engine of the AI text at the cursor: the search's own `llama-server` with the text model, started when a question
//! needs it and ended after its idle time. It shares the GPU with the vectors engine, and the search has priority: the
//! text engine takes only the memory that is free, and a vectors engine that has not the memory for its start ends it
//! first.

use super::engine::{self, EngineSpec, KeepWarm, LocalEngine, Serves};
use super::engine_pick::{Plan, Visible};
use super::{Search, engine_hold, engine_limits, engine_setup, install};
use hrafn_embed::{TEXT_MODEL, default_gguf};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The text engine's context in tokens: a question and its answer.
const CONTEXT: u32 = 8192;

/// The one text engine, with the key of the settings and the device it was made for.
pub type TextSlot = Arc<Mutex<Option<(String, Arc<LocalEngine>)>>>;

/// What the text engine runs: the model GGUF on EXE's `llama-server`, started on demand and ended after its idle time.
pub fn spec(
    exe: PathBuf,
    gguf: PathBuf,
    device: String,
    limits: engine_limits::Limits,
    systemd: Option<PathBuf>,
    devices: Arc<engine_hold::Devices>,
) -> EngineSpec {
    let id = TEXT_MODEL.id;
    EngineSpec {
        serves: Serves::Text,
        make_room: None,
        exe,
        gguf,
        // it writes no vectors: the record only names an engine's vectors
        record: (default_gguf().record)(super::EMBED_TEXT_VERSION),
        label: format!("the text engine ({id} on {device})"),
        ctx: CONTEXT,
        ubatch: engine::DOC_REQUEST_TOKENS,
        idle: engine::IDLE,
        selfcheck: None,
        device: Some(device),
        limits,
        systemd,
        hold: Some({
            let probe = Arc::new(engine_hold::Probe::new());
            Arc::new(move |b: &saman::Blocking, d: &str, own: &[i32]| probe.foreign(b, d, own))
        }),
        free: Some(Arc::new(engine_hold::free_native)),
        devices,
        keep_warm: KeepWarm::OnDemand,
    }
}

/// The hook by which a vectors engine takes the memory of the text engine.
pub fn make_room(slot: &TextSlot) -> engine::MakeRoom {
    let slot = slot.clone();
    Arc::new(move || {
        let held = saman::lock(&slot).as_ref().map(|(_, e)| e.clone());
        Box::pin(async move {
            if let Some(engine) = held {
                tracing::info!("search: the text engine gives its video memory to the search");
                engine.close().await;
            }
        })
    })
}

/// The files an `Installed` row of the text model describes: its GGUF, and each of ASSETS' `llama-server`.
pub(crate) fn files(models: &Path, cache: &Path, assets: &[String]) -> Vec<install::Described> {
    let pin = TEXT_MODEL;
    let mut files = vec![(models.join(pin.id).join(pin.file), Some(pin.bytes))];
    // the engine's row describes its own GGUF first: the rest are the assets
    files.extend(
        super::engine_files(models, cache, assets)
            .into_iter()
            .skip(1),
    );
    files
}

impl Search {
    /// The port of the text engine for SETTINGS, started when it does not run. An error says in words why there is none.
    /// The model is never downloaded here.
    pub async fn text_port(&self, settings: &engine_setup::EngineSettings) -> villa::Result<u16> {
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(villa::Error::unavailable("the hub stops"));
        }
        let engine = self.text_engine(settings).await;
        let engine = engine.map_err(villa::Error::unavailable)?;
        let port = engine.port().await;
        port.map_err(|e| villa::Error::unavailable(e.0))
    }

    async fn text_engine(
        &self,
        settings: &engine_setup::EngineSettings,
    ) -> Result<Arc<LocalEngine>, String> {
        let cache: PathBuf = self
            .models
            .parent()
            .map(Path::to_path_buf)
            .ok_or("the hub has no cache folder")?;
        let models = self.models.clone();
        let row = self
            .installs
            .ready(TEXT_MODEL.id, |assets| files(&models, &cache, assets))
            .await
            .ok_or_else(|| {
                format!(
                    "the text model is not downloaded; `drgnx search download {}` lists its files and sizes",
                    TEXT_MODEL.id
                )
            })?;
        let machine = self.machine().await;
        let (c, st, assets) = (cache.clone(), settings.clone(), row.assets.clone());
        let resolved = crate::clock::blocking(move |b| {
            // planned as on AC: whether it runs on battery is the caller's setting
            engine_setup::resolve(b, &c, &machine, &Visible::from_env(), &st, false, &assets)
        })
        .await
        .map_err(|e| format!("the engine's setup did not finish: {e}"))?;
        let (asset, device) = match &resolved.plan {
            Plan::Gpu { members, .. } => members
                .first()
                .map(|m| (m.asset, m.device.id.clone()))
                .ok_or("no device for the engine")?,
            Plan::Cpu { asset, .. } => (*asset, "none".to_string()),
            Plan::Wait { .. } => return Err(resolved.plan.wait_text().unwrap_or_default()),
        };
        let exe = resolved
            .assets
            .iter()
            .find(|s| s.asset == asset)
            .and_then(|s| s.exe.clone())
            .ok_or("the engine is not installed")?;
        let key = format!("{}|{}@{device}", settings.key(), asset.id());
        let old = {
            let mut slot = saman::lock(&self.text);
            if let Some((held, engine)) = slot.as_ref()
                && *held == key
            {
                return Ok(engine.clone());
            }
            slot.take()
        };
        if let Some((_, old)) = old {
            old.stop().await;
        }
        let pin = TEXT_MODEL;
        let engine = Arc::new(LocalEngine::new(spec(
            exe,
            self.models.join(pin.id).join(pin.file),
            device,
            settings.limits,
            super::engine_systemd().await,
            self.devices.clone(),
        )));
        let mut slot = saman::lock(&self.text);
        Ok(slot.get_or_insert((key, engine)).1.clone())
    }

    /// The text engine ends for good (the hub's stop).
    pub(super) async fn stop_text(&self) {
        let held = saman::lock(&self.text).take();
        if let Some((_, engine)) = held {
            engine.stop().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_engine_keeps_no_prompt_cache_in_main_memory() {
        let args = Serves::Text.args();
        assert_eq!(args, ["--cache-ram", "0"]);
        assert!(!Serves::Vectors.args().contains(&"--cache-ram"));
        assert!(!args.contains(&"--embedding"));
    }

    #[test]
    fn its_row_describes_the_model_and_the_servers_and_no_vectors_model() {
        let got = files(
            Path::new("/m"),
            Path::new("/c"),
            &["no-such-asset".to_string()],
        );
        assert_eq!(
            got[0],
            (
                Path::new("/m").join(TEXT_MODEL.id).join(TEXT_MODEL.file),
                Some(TEXT_MODEL.bytes)
            )
        );
        assert_eq!(got.len(), 2);
    }
}
