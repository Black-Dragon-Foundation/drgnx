//! The engine of the AI text at the cursor: the search's own `llama-server` with the text model, started when a question
//! needs it and ended after its idle time. It shares the GPU with the vectors engine, and the search has priority: the
//! text engine takes only the memory that is free, and a vectors engine that has not the memory for its start ends it
//! first.

use super::engine::{self, EngineSpec, KeepWarm, LocalEngine, Serves};
use super::engine_pick::{Plan, Visible, question_on_battery};
use super::{Search, engine_hold, engine_limits, engine_owner, engine_setup, install, power};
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

/// What the text model's download fetches: its GGUF and each of ASSETS that no install holds (HELD), so it downloads no
/// second engine when the search has one.
pub(crate) fn download_items(
    assets: &[&'static hrafn_embed::EngineAsset],
    held: &[String],
) -> Vec<(String, u64)> {
    let mut items = vec![(TEXT_MODEL.id.to_string(), TEXT_MODEL.bytes)];
    for a in assets.iter().filter(|a| !held.contains(&a.id())) {
        items.push((a.id(), a.bytes));
        if let Some(rt) = a.runtime {
            items.push((rt.dir_name().to_string(), rt.bytes));
        }
    }
    items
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
        // read as the engine's owner reads it, so both plan for the same GPU
        let machine = engine_owner::Resolver::read_machine(self.engine.resolver()).await;
        // one engine program for search and text: planned with the installed assets of the search when it has an engine,
        // and with its view of the power, so both get the same build on the same GPU
        let assets = self.engine_ready().await.map_or(row.assets, |r| r.assets);
        let (c, st) = (cache.clone(), settings.clone());
        let resolved = crate::clock::blocking(move |b| {
            let on_battery = power::on_battery(b, &power::root());
            let on_battery = question_on_battery(&st.cfg, on_battery);
            engine_setup::resolve(
                b,
                &c,
                &machine,
                &Visible::from_env(),
                &st,
                on_battery,
                &assets,
            )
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
    use super::super::engine_pick;
    use super::super::send::{Gate, NotOfFiles};
    use super::super::{engine_install, engine_owner};
    use super::*;
    use hrafn::rerank::Reranker;

    /// Proves: one engine program with one process for each model. The vectors, the reranker and the text start the
    /// same `llama-server` file on the same GPU, and the text model's download brings no second engine.
    #[test]
    fn vectors_reranker_and_text_start_the_same_engine_program() {
        use std::os::unix::fs::PermissionsExt;
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let env =
                runstav::paths::Env::new(&[(stig::HOME_VAR, dir.path().to_str().unwrap())], 1);
            let models = super::super::models_root(&env);
            let cache = models.parent().unwrap().to_path_buf();
            let gguf = default_gguf();
            let asset = hrafn_embed::engine_for(std::env::consts::OS, std::env::consts::ARCH)
                .expect("an engine for this machine");
            let exe = engine_install::exe_path(asset, &engine_install::dir_for(&cache, asset));
            let starts = dir.path().join("starts");
            let (script, log) = (exe.clone(), starts.clone());
            let pins = [gguf.pin(), hrafn_embed::RERANK_MODEL, TEXT_MODEL];
            let root = models.clone();
            crate::clock::blocking(move |b| {
                for pin in pins {
                    let file = root.join(pin.id).join(pin.file);
                    eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                    // sparse: only its size is read
                    eitri::create_exclusive(b, &file, 0o666)
                        .map_err(std::io::Error::from)
                        .unwrap()
                        .set_len(pin.bytes)
                        .unwrap();
                }
                eitri::fs::create_dir_all(b, script.parent().unwrap()).unwrap();
                // it lists one GPU, and each start writes its own path and arguments and ends
                let body = format!(
                    "#!/bin/sh\nif [ \"$1\" = --list-devices ]; then\n\
                     echo '  Vulkan0: Intel UHD (16384 MiB, 16000 MiB free)'; exit 0\nfi\n\
                     echo \"$0 $*\" >> '{}'\nexit 1\n",
                    log.display()
                );
                eitri::fs::write(b, &script, body).unwrap();
                eitri::fs::set_permissions(b, &script, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            })
            .await
            .unwrap();
            let (store, db) = super::super::kept::open_test(dir.path()).await;
            let owners = saman::tree::Tree::new("test-search", saman::tree::Mode::InOrder);
            let parsers = Arc::new(hrafn::chunk::Parsers::text_only());
            let search = Arc::new(Search::new(&env, db, parsers, owners));
            search.start();
            let gpu = engine_pick::HostGpu {
                vendor: engine_pick::Vendor::Intel,
                name: "Intel UHD".into(),
                vram_mib: None,
                integrated: true,
                gfx: None,
            };
            *saman::lock(&search.engine.resolver().fixed) = Some(engine_pick::Machine {
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                gpus: vec![gpu],
                ..engine_pick::Machine::default()
            });
            for id in [gguf.id, TEXT_MODEL.id] {
                let installs = search.installs();
                let begin = install::Event::Start(install::By::Download);
                installs.apply(id, begin).await.unwrap();
                let done = install::Event::Done {
                    sha: "ab".into(),
                    assets: vec![asset.id()],
                };
                installs.apply(id, done).await.unwrap();
            }
            let settings = engine_setup::EngineSettings::default();
            let question = engine_owner::Purpose::Question;
            let access = search.access(true, &settings, false, question).await;
            let pool = access.pool().expect("a pool").clone();
            let gate = Gate::not_of_files(NotOfFiles::Fixed);
            // every start of this stand-in fails: what it was started as is the proof
            drop(pool.embed_docs(&["a".to_string()], &gate).await);
            let reranker = pool.reranker().expect("the reranker's file is there");
            drop(reranker.gated(gate).score("a", &["b".to_string()]).await);
            let why = search.text_port(&settings).await;
            let why = why.expect_err("the stand-in ends at once");
            let read = starts.clone();
            let lines = crate::clock::blocking(move |b| {
                eitri::fs::read_to_string(b, &read).unwrap_or_default()
            })
            .await
            .unwrap();
            search.stop().await;
            super::super::kept::end_test(store).await;
            let program = exe.display().to_string();
            for flag in ["--embedding", "--reranking", "--cache-ram 0"] {
                let line = lines.lines().find(|l| l.contains(flag));
                let line = line.unwrap_or_else(|| panic!("{flag} in {lines}; the text: {why}"));
                assert!(line.starts_with(&program), "{line}");
                assert!(line.contains("--device Vulkan0"), "{line}");
            }
            // the search has the engine: the text model's download is its one file
            let items = download_items(&[asset], &[asset.id()]);
            assert_eq!(items, [(TEXT_MODEL.id.to_string(), TEXT_MODEL.bytes)]);
        })
    }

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
