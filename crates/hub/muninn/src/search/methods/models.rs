//! The hub's embedders and model installs: what `search/embedders` reports, the chain, and the model and engine
//! downloads and imports (docs/develop/runtime.md, "Hrafn"). A second `impl Hub`: the state is [`Hub`]'s, in `methods`.

use super::super::install::{By, Gone, ImportError, Install, InstallFailure};
use super::*;
use hrafn_embed::cache::model_dir;
use hrafn_embed::download_bytes;

/// HAVE of OF, in whole percent.
fn percent(have: u64, of: u64) -> u32 {
    u32::try_from(have.min(of).saturating_mul(100) / of.max(1)).unwrap_or(100)
}

/// What a download of the text model fetches.
struct TextPlan {
    assets: Vec<&'static hrafn_embed::EngineAsset>,
    held: Vec<String>,
    items: Vec<(String, u64)>,
    bytes: u64,
}

impl Hub {
    pub(super) async fn embedders(&self, host: &dyn Host) -> Result<w::EmbeddersAnswer, Error> {
        let spec = default_model();
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        // the install row's state: its files only checked for an installed one
        let ready = search.builtin_ready().await.is_some();
        let row = search.installs().row(spec.id).await;
        let progress = saman::lock(&self.download)
            .get(spec.id)
            .copied()
            .unwrap_or_default();
        let (st, held, failed) = match &row {
            _ if ready => ("ready", download_bytes(spec), None),
            Some(Install::Installing {
                by: By::Download, ..
            }) => ("downloading", progress.have.min(progress.total), None),
            Some(Install::Installing { by: By::Import, .. }) => ("importing", 0, None),
            Some(r @ Install::Failed { .. }) => ("failed", 0, Some(r.text())),
            Some(r @ Install::NotInstalled { .. }) => ("gone", 0, Some(r.text())),
            Some(Install::Installed { .. }) | None => ("missing", 0, None),
        };
        let builtin = self.builtin().await;
        let mut servers = Vec::new();
        let mut preferred = None;
        for s in self.servers(host).await {
            let url = s.base().to_owned();
            let family = crate::embed::answered_family(&url).await;
            let id = if family.is_some() {
                self.probed(&s).await
            } else {
                None
            };
            if let Some(i) = &id
                && preferred.is_none()
            {
                preferred = Some(i.fp.hex());
            }
            servers.push(w::ServerInfo {
                kind: s.kind().to_string(),
                url,
                fingerprint: id.as_ref().map(|i| i.fp.hex()),
                label: id
                    .as_ref()
                    .map_or_else(|| s.provider().to_owned(), |i| i.label.clone()),
                answering: family.is_some(),
                family: family.map(str::to_string),
            });
        }
        let builtin_id = super::super::builtin_identity(spec);
        if preferred.is_none() && Self::builtin_on(host)? && builtin.is_some() {
            preferred = Some(builtin_id.fp.hex());
        }
        let facts = worker_status(builtin.as_deref());
        Ok(w::EmbeddersAnswer {
            builtin: w::BuiltinInfo {
                model: spec.id.to_string(),
                fingerprint: builtin_id.fp.hex(),
                label: builtin_id.label,
                state: st.to_string(),
                bytes: download_bytes(spec),
                downloaded: held,
                error: failed,
                device: facts.device,
            },
            servers,
            prefer: preferred,
            chain: host.chain_entries().await?,
        })
    }

    pub(super) async fn model_download(
        &self,
        host: &dyn Host,
        p: w::DownloadParams,
    ) -> Result<w::Started, Error> {
        let dirs = self.dirs()?;
        if p.model.as_str() == hrafn_embed::default_gguf().id {
            return self.engine_download(host, p).await;
        }
        if p.model.as_str() == hrafn_embed::TEXT_MODEL.id {
            return self.text_download(host, p).await;
        }
        let spec = super::super::model(p.model.as_str()).ok_or_else(|| {
            error(
                ErrorCode::InvalidParams,
                format!("no model {}", p.model.as_str()),
                Some("model"),
            )
        })?;
        let consent = super::super::Consent {
            model: spec.id.to_string(),
            bytes: p.consent.bytes,
            at: clock::wall_secs(),
        };
        if p.consent.bytes != download_bytes(spec) {
            let items: Vec<(String, u64)> = spec
                .files
                .iter()
                .map(|f| (f.name.to_string(), f.bytes))
                .collect();
            let (_, text) =
                super::super::engine_setup::consent_text(spec.id, p.consent.bytes, &items);
            return Err(error(ErrorCode::InvalidParams, text, Some("consent.bytes")));
        }
        let mirror = reads::MODEL_MIRROR.get(&*host.reads()).map_err(internal)?;
        let base = super::super::model_base(mirror.as_deref())
            .map_err(|m| error(ErrorCode::InvalidParams, m, None))?;
        let installs = self
            .search
            .get()
            .ok_or_else(|| internal("search"))?
            .installs()
            .clone();
        // one install of a model at a time: a second download while one runs joins it
        if installs
            .apply(spec.id, Event::Start(By::Download))
            .await
            .is_err()
        {
            return Ok(w::Started { started: false });
        }
        super::super::store_consent(&dirs.kept, &consent).await;
        let total = download_bytes(spec);
        saman::lock(&self.download).insert(spec.id.to_owned(), Progress { have: 0, total });
        let (progress_state, projects) = (self.download.clone(), self.projects.clone());
        let me = self.this.clone();
        let root = super::super::models_root(&dirs.env);
        clock::spawn("search:download", async move {
            let progress = {
                let state = progress_state.clone();
                move |have: u64, total: u64| {
                    saman::lock(&state).insert(spec.id.to_owned(), Progress { have, total });
                }
            };
            let result = download(spec, &root, &base, &consent, &progress).await;
            let failed = result.as_ref().err().map(|e| format!("{e:?}"));
            saman::lock(&progress_state).remove(spec.id);
            annall::done(
                installs
                    .apply(spec.id, install_end(spec.revision, Vec::new(), failed))
                    .await,
                "search: install",
            );
            if result.is_ok() {
                reopen(&projects, me).await;
            }
        });
        Ok(w::Started { started: true })
    }

    /// `search/model-download` of the engine's GGUF: the GGUF and this machine's engine asset under one consent, whose
    /// bytes are their sum. The consent is stored first (the engine runs only with it), then both are fetched, the
    /// GGUF from the model host (or the mirror), the asset from its pinned URL.
    async fn engine_download(
        &self,
        host: &dyn Host,
        p: w::DownloadParams,
    ) -> Result<w::Started, Error> {
        let dirs = self.dirs()?;
        let gguf = hrafn_embed::default_gguf();
        // the assets the settings and this machine's GPUs name: the vendor's build per GPU (CUDA, ROCm, Metal, else Vulkan)
        let settings =
            super::super::engine_setup::EngineSettings::read(&*host.reads()).map_err(internal)?;
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let machine = search.machine().await;
        let installs = search.installs().clone();
        let cache = paths::cache_dir(&dirs.env);
        // the assets the install row names: what an earlier install holds (the download skips what it holds)
        let held = match installs.row(gguf.id).await {
            Some(Install::Installed { assets, .. }) => assets,
            _ => Vec::new(),
        };
        let resolved = {
            let (cache, st) = (cache.clone(), settings.clone());
            clock::blocking(move |b| {
                super::super::engine_setup::resolve(
                    b,
                    &cache,
                    &machine,
                    &super::super::engine_pick::Visible::from_env(),
                    &st,
                    false,
                    &held,
                )
            })
            .await
            .map_err(internal)?
        };
        let assets: Vec<&'static hrafn_embed::EngineAsset> =
            resolved.assets.iter().map(|s| s.asset).collect();
        if assets.is_empty() {
            return Err(error(
                ErrorCode::NotAllowed,
                format!(
                    "no GPU engine to download for this machine (no usable GPU, or no build pinned for it). Options:\n  {}",
                    super::super::engine_pick::no_gpu_options().join("\n  ")
                ),
                Some("model"),
            ));
        }
        // the pinned models first (the embedder's GGUF, the reranker's), then this machine's engine assets
        let pins = hrafn_embed::engine_pins();
        let mut items: Vec<(String, u64)> =
            pins.iter().map(|p| (p.id.to_string(), p.bytes)).collect();
        for a in &assets {
            items.push((a.id(), a.bytes));
            if let Some(rt) = a.runtime {
                items.push((rt.dir_name().to_string(), rt.bytes));
            }
        }
        let (total, text) =
            super::super::engine_setup::consent_text(gguf.id, p.consent.bytes, &items);
        if p.consent.bytes != total {
            return Err(error(ErrorCode::InvalidParams, text, Some("consent.bytes")));
        }
        let mirror = reads::MODEL_MIRROR.get(&*host.reads()).map_err(internal)?;
        let base = super::super::model_base(mirror.as_deref())
            .map_err(|m| error(ErrorCode::InvalidParams, m, None))?;
        // one install of a model at a time: a second download while one runs joins it
        if installs
            .apply(gguf.id, Event::Start(By::Download))
            .await
            .is_err()
        {
            return Ok(w::Started { started: false });
        }
        saman::lock(&self.download).insert(gguf.id.to_owned(), Progress { have: 0, total });
        let consent = super::super::Consent {
            model: gguf.id.to_string(),
            bytes: total,
            at: clock::wall_secs(),
        };
        super::super::store_engine_consent(&dirs.kept, &consent).await;
        let (state, projects) = (self.download.clone(), self.projects.clone());
        let me = self.this.clone();
        let models = super::super::models_root(&dirs.env);
        let engine_dirs: Vec<PathBuf> = assets
            .iter()
            .map(|a| super::super::engine_install::dir_for(&cache, a))
            .collect();
        clock::spawn("search:download", async move {
            let held = |have: u64| {
                saman::lock(&state).insert(gguf.id.to_owned(), Progress { have, total });
            };
            let mut result: Result<(), super::super::DownloadError> = Ok(());
            let mut before: u64 = 0;
            for pin in &pins {
                if result.is_err() {
                    break;
                }
                let at = before;
                result =
                    super::super::download_pin(pin, &models, &base, &|have| held(at + have)).await;
                before += pin.bytes;
            }
            for (asset, dir) in assets.iter().zip(&engine_dirs) {
                if result.is_err() {
                    break;
                }
                let asset_consent = super::super::Consent {
                    model: asset.id(),
                    bytes: asset.total_bytes(),
                    at: consent.at,
                };
                result = super::super::engine_install::install_with(
                    asset,
                    &asset_consent,
                    dir,
                    &|have| held(before + have),
                )
                .await
                .map(|_| ());
                before += asset.total_bytes();
            }
            let failed = result.as_ref().err().map(|e| format!("{e:?}"));
            saman::lock(&state).remove(gguf.id);
            let ids = assets.iter().map(|a| a.id()).collect();
            annall::done(
                installs
                    .apply(gguf.id, install_end(gguf.sha256, ids, failed))
                    .await,
                "search: install",
            );
            if result.is_ok() {
                reopen(&projects, me).await;
            }
        });
        Ok(w::Started { started: true })
    }

    /// The pinned model of the AI text.
    fn text_pin(&self) -> hrafn_embed::Pin {
        #[cfg(test)]
        if let Some(pin) = self.stand.get() {
            return *pin;
        }
        hrafn_embed::TEXT_MODEL
    }

    /// What a download of the text model fetches now on this machine: the engine assets that it needs, those of them
    /// that no install holds, and the bytes of the whole, which the user consents to.
    async fn text_plan(&self, host: &dyn Host) -> Result<TextPlan, Error> {
        // a test's model has its engine here already, whatever the machine is: it downloads the model alone
        #[cfg(test)]
        if let Some(pin) = self.stand.get() {
            let asset = &hrafn_embed::ENGINES[0];
            return Ok(TextPlan {
                assets: vec![asset],
                held: vec![asset.id()],
                items: vec![(pin.id.to_owned(), pin.bytes)],
                bytes: pin.bytes,
            });
        }
        let dirs = self.dirs()?;
        let settings =
            super::super::engine_setup::EngineSettings::read(&*host.reads()).map_err(internal)?;
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let machine = search.machine().await;
        let installs = search.installs().clone();
        let cache = paths::cache_dir(&dirs.env);
        // the assets that either engine's install holds
        let mut held = Vec::new();
        for id in [hrafn_embed::default_gguf().id, hrafn_embed::TEXT_MODEL.id] {
            if let Some(Install::Installed { assets, .. }) = installs.row(id).await {
                held.extend(assets);
            }
        }
        let resolved = {
            let (cache, st, held) = (cache.clone(), settings.clone(), held.clone());
            clock::blocking(move |b| {
                super::super::engine_setup::resolve(
                    b,
                    &cache,
                    &machine,
                    &super::super::engine_pick::Visible::from_env(),
                    &st,
                    false,
                    &held,
                )
            })
            .await
            .map_err(internal)?
        };
        let assets: Vec<&'static hrafn_embed::EngineAsset> =
            resolved.assets.iter().map(|s| s.asset).collect();
        let items = super::super::text_engine::download_items(&assets, &held);
        let bytes = items.iter().map(|i| i.1).sum();
        Ok(TextPlan {
            assets,
            held,
            items,
            bytes,
        })
    }

    /// `search/text-model`: what the editor shows before and while the model of the AI text comes. With `seen` it
    /// answers when the download is at another percent, or has ended.
    pub(super) async fn text_model(
        &self,
        host: &dyn Host,
        p: w::TextModelParams,
    ) -> Result<w::TextModelAnswer, Error> {
        let mut moved = self.moved.subscribe();
        loop {
            let said = self.text_model_now(host).await?;
            if p.seen.is_none() || said.have.map(|have| percent(have, said.bytes)) != p.seen {
                return Ok(said);
            }
            moved.changed().await.map_err(internal)?;
        }
    }

    async fn text_model_now(&self, host: &dyn Host) -> Result<w::TextModelAnswer, Error> {
        let pin = self.text_pin();
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let row = search.installs().row(pin.id).await;
        let progress = saman::lock(&self.download)
            .get(pin.id)
            .copied()
            .unwrap_or_default();
        let have = matches!(row, Some(Install::Installing { .. }))
            .then(|| progress.have.min(progress.total));
        let installed = matches!(row, Some(Install::Installed { .. }));
        // while it comes, the whole is what the consent named
        let bytes = match have {
            Some(_) => progress.total,
            None => self.text_plan(host).await?.bytes,
        };
        let mirror = reads::MODEL_MIRROR.get(&*host.reads()).map_err(internal)?;
        let base = super::super::model_base(mirror.as_deref())
            .map_err(|m| error(ErrorCode::InvalidParams, m, None))?;
        let source = base.host().unwrap_or_default().to_owned();
        let failed = match &row {
            Some(Install::Failed {
                reason: InstallFailure::Download { detail },
            }) if detail == "Offline" => Some(format!("{source} did not answer.")),
            Some(
                r @ (Install::Failed { .. }
                | Install::NotInstalled {
                    reason: Gone::FileGone { .. },
                }),
            ) => Some(r.text()),
            _ => None,
        };
        let here = match installed || have.is_some() {
            true => None,
            false => self.text_here().await?,
        };
        Ok(w::TextModelAnswer {
            model: pin.id.to_string(),
            name: "Qwen2.5-Coder 1.5B".to_owned(),
            licence: pin.licence.to_string(),
            source,
            bytes,
            installed,
            have,
            error: failed,
            here,
            runs: self.text_runs(host).await?,
        })
    }

    /// The bytes of the text model's file that are on this machine, of a download that did not end.
    async fn text_here(&self) -> Result<Option<u64>, Error> {
        let dirs = self.dirs()?;
        let pin = self.text_pin();
        let dir = super::super::models_root(&dirs.env).join(pin.id);
        let part = hrafn_embed::cache::part_path(&dir, &pin.model_file());
        let whole = dir.join(pin.file);
        clock::blocking(move |b| {
            let size = |p: &std::path::Path| eitri::fs::metadata(b, p).ok().map(|m| m.len());
            size(&whole).or_else(|| size(&part)).filter(|n| *n > 0)
        })
        .await
        .map_err(internal)
    }

    /// What the text model runs on, from what the machine offers (no process is asked).
    async fn text_runs(&self, host: &dyn Host) -> Result<w::AiRuns, Error> {
        use super::super::engine_pick::{NoGpu, Visible, planned_gpu};
        let settings =
            super::super::engine_setup::EngineSettings::read(&*host.reads()).map_err(internal)?;
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let machine = search.machine().await;
        Ok(match planned_gpu(&machine, &Visible::from_env()) {
            Some(_) => w::AiRuns::Card,
            None if matches!(settings.cfg.no_gpu, NoGpu::Cpu | NoGpu::CpuIdle) => w::AiRuns::Cpu,
            None => w::AiRuns::Nothing,
        })
    }

    /// `search/model-download-stop`: the running download ends and keeps what came; whether one was running.
    pub(in crate::search) fn model_download_stop(&self, p: &w::StopDownloadParams) -> bool {
        let stop = saman::lock(&self.stops).remove(p.model.as_str());
        stop.is_some_and(|stop| stop.send(()).is_ok())
    }

    /// `search/model-download` of the text model: its GGUF and the engine assets this machine lacks, under one consent
    /// whose bytes are their sum. It grants nothing to the vectors engine, which has its own consent.
    async fn text_download(
        &self,
        host: &dyn Host,
        p: w::DownloadParams,
    ) -> Result<w::Started, Error> {
        let dirs = self.dirs()?;
        let pin = self.text_pin();
        let installs = self
            .search
            .get()
            .ok_or_else(|| internal("search"))?
            .installs()
            .clone();
        let cache = paths::cache_dir(&dirs.env);
        let TextPlan {
            assets,
            held,
            items,
            ..
        } = self.text_plan(host).await?;
        if assets.is_empty() {
            return Err(error(
                ErrorCode::NotAllowed,
                "no engine to download for this machine".to_owned(),
                Some("model"),
            ));
        }
        let missing: Vec<&'static hrafn_embed::EngineAsset> = assets
            .iter()
            .copied()
            .filter(|a| !held.contains(&a.id()))
            .collect();
        let (total, text) =
            super::super::engine_setup::consent_text(pin.id, p.consent.bytes, &items);
        if p.consent.bytes != total {
            return Err(error(ErrorCode::InvalidParams, text, Some("consent.bytes")));
        }
        let mirror = reads::MODEL_MIRROR.get(&*host.reads()).map_err(internal)?;
        let base = super::super::model_base(mirror.as_deref())
            .map_err(|m| error(ErrorCode::InvalidParams, m, None))?;
        if installs
            .apply(pin.id, Event::Start(By::Download))
            .await
            .is_err()
        {
            return Ok(w::Started { started: false });
        }
        saman::lock(&self.download).insert(pin.id.to_owned(), Progress { have: 0, total });
        let consent = super::super::Consent {
            model: pin.id.to_string(),
            bytes: total,
            at: clock::wall_secs(),
        };
        super::super::store_text_consent(&dirs.kept, &consent).await;
        let state = self.download.clone();
        let moved = self.moved.clone();
        moved.send_replace(());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        saman::lock(&self.stops).insert(pin.id.to_owned(), stop);
        let models = super::super::models_root(&dirs.env);
        let engine_dirs: Vec<PathBuf> = missing
            .iter()
            .map(|a| super::super::engine_install::dir_for(&cache, a))
            .collect();
        clock::spawn("search:download", async move {
            let have = |have: u64| {
                saman::lock(&state).insert(pin.id.to_owned(), Progress { have, total });
                moved.send_replace(());
            };
            let work = async {
                let mut result = super::super::download_pin(&pin, &models, &base, &have).await;
                let mut before = pin.bytes;
                for (asset, dir) in missing.iter().zip(&engine_dirs) {
                    if result.is_err() {
                        break;
                    }
                    let asset_consent = super::super::Consent {
                        model: asset.id(),
                        bytes: asset.total_bytes(),
                        at: consent.at,
                    };
                    result = super::super::engine_install::install_with(
                        asset,
                        &asset_consent,
                        dir,
                        &|got| have(before + got),
                    )
                    .await
                    .map(|_| ());
                    before += asset.total_bytes();
                }
                result
            };
            let end = tokio::select! {
                Ok(()) = stopped => Event::Stop,
                result = work => {
                    let failed = result.as_ref().err().map(|e| format!("{e:?}"));
                    let ids = assets.iter().map(|a| a.id()).collect();
                    install_end(pin.sha256, ids, failed)
                }
            };
            saman::lock(&state).remove(pin.id);
            annall::done(installs.apply(pin.id, end).await, "search: install");
            moved.send_replace(());
        });
        Ok(w::Started { started: true })
    }

    /// `search/text-engine`: the port of the engine of the AI text, started when it does not run, or why there is none.
    pub(in crate::search) async fn text_engine_port(
        &self,
        host: &dyn Host,
        p: w::TextEngineParams,
    ) -> Result<w::TextEngineAnswer, Error> {
        let off = |why: String| w::TextEngineAnswer {
            port: None,
            off: Some(why),
        };
        if p.stop_on_battery {
            let on_battery = clock::blocking(|b| {
                super::super::power::on_battery(b, &super::super::power::root())
            })
            .await
            .map_err(internal)?;
            if on_battery {
                return Ok(off("Off: on battery".into()));
            }
        }
        let settings =
            super::super::engine_setup::EngineSettings::read(&*host.reads()).map_err(internal)?;
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        Ok(match search.text_port(&settings).await {
            Ok(port) => w::TextEngineAnswer {
                port: Some(port),
                off: None,
            },
            Err(why) => off(why.to_string()),
        })
    }

    /// `search/model-import`: a model's files from a folder on this machine (an air-gapped install), through the same
    /// install transition as a download: the built-in model's files, or the engine's GGUF with this machine's engine
    /// assets (their archives as the download names them). Every file's sum is checked first; it is linked on the same
    /// filesystem, copied across. A missing or wrong file fails the import and names it; an import while an install of
    /// the model runs is refused.
    pub(super) async fn model_import(
        &self,
        host: &dyn Host,
        p: w::ModelImportParams,
    ) -> Result<w::ModelImportAnswer, Error> {
        let started = clock::now();
        let dirs = self.dirs()?;
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let installs = search.installs().clone();
        let model = p.model.as_str().to_owned();
        let from = PathBuf::from(p.from.as_str());
        if !eitri::fs::is_dir_async(&from).await {
            return Err(error(
                ErrorCode::InvalidParams,
                format!("{} is not a folder", from.display()),
                Some("from"),
            ));
        }
        let gguf = hrafn_embed::default_gguf();
        let cache = paths::cache_dir(&dirs.env);
        let engine = model == gguf.id;
        let (spec, assets) = if engine {
            let settings = super::super::engine_setup::EngineSettings::read(&*host.reads())
                .map_err(internal)?;
            let machine = search.machine().await;
            let c = cache.clone();
            let resolved = clock::blocking(move |b| {
                super::super::engine_setup::resolve(
                    b,
                    &c,
                    &machine,
                    &super::super::engine_pick::Visible::from_env(),
                    &settings,
                    false,
                    &[],
                )
            })
            .await
            .map_err(internal)?;
            let assets: Vec<&'static hrafn_embed::EngineAsset> =
                resolved.assets.iter().map(|s| s.asset).collect();
            if assets.is_empty() {
                return Err(error(
                    ErrorCode::NotAllowed,
                    "no GPU engine for this machine (no usable GPU, or no build pinned for it)",
                    Some("model"),
                ));
            }
            (None, assets)
        } else {
            let spec = super::super::model(&model).ok_or_else(|| {
                error(
                    ErrorCode::InvalidParams,
                    format!("no model {model}"),
                    Some("model"),
                )
            })?;
            (Some(spec), Vec::new())
        };
        installs
            .apply(&model, Event::Start(By::Import))
            .await
            .map_err(|r| install_refused(&model, r))?;
        let models = super::super::models_root(&dirs.env);
        let placed: Result<(String, Vec<String>), ImportError> = match spec {
            Some(spec) => {
                let (from, dir) = (from.clone(), model_dir(&models, spec));
                clock::blocking(move |b| {
                    for f in spec.files {
                        super::super::install::place(b, &from, &dir, f)?;
                    }
                    Ok((spec.revision.to_owned(), Vec::new()))
                })
                .await
                .unwrap_or_else(|e| Err(ImportError::Io(e.to_string())))
            }
            None => {
                let (f, dir) = (from.clone(), models.join(gguf.id));
                let mut got = clock::blocking(move |b| {
                    super::super::install::place(b, &f, &dir, &gguf.model_file()).map(|_| ())
                })
                .await
                .unwrap_or_else(|e| Err(ImportError::Io(e.to_string())));
                for a in &assets {
                    if got.is_err() {
                        break;
                    }
                    let dir = super::super::engine_install::dir_for(&cache, a);
                    got = super::super::engine_install::import(a, &from, &dir)
                        .await
                        .map(|_| ());
                }
                got.map(|()| {
                    (
                        gguf.sha256.to_owned(),
                        assets.iter().map(|a| a.id()).collect(),
                    )
                })
            }
        };
        let begun = super::super::install::phase("files", &model, started);
        let (sha, ids) = match placed {
            Ok(done) => done,
            Err(e) => {
                annall::done(
                    installs
                        .apply(
                            &model,
                            Event::Fail {
                                detail: e.to_string(),
                            },
                        )
                        .await,
                    "search: install",
                );
                return Err(error(
                    ErrorCode::InvalidParams,
                    format!("{model} was not imported: {e}"),
                    Some("from"),
                ));
            }
        };
        if engine {
            // the import is the user's act: the engine may run, as after a consented download
            let bytes = gguf.bytes + assets.iter().map(|a| a.total_bytes()).sum::<u64>();
            let consent = super::super::Consent {
                model: gguf.id.to_string(),
                bytes,
                at: clock::wall_secs(),
            };
            super::super::store_engine_consent(&dirs.kept, &consent).await;
        }
        installs
            .apply(
                &model,
                Event::Done {
                    sha: sha.clone(),
                    assets: ids.clone(),
                },
            )
            .await
            .map_err(|r| internal(format!("{model}: {r}")))?;
        let begun = super::super::install::phase("recorded", &model, begun);
        reopen(&self.projects, self.this.clone()).await;
        super::super::install::phase("reopen", &model, begun);
        super::super::install::phase("installed", &model, started);
        Ok(w::ModelImportAnswer {
            model,
            sha,
            assets: ids,
        })
    }
}
