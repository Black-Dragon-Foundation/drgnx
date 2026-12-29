//! The user's settings that the search reads (docs/develop/hub.md, "Settings by name"). This is the one place of the crate
//! that names a setting to read: the service of the search declares [`NAMES`], so a setting that is not here is not there.

use hattr::{ProviderEntry, RoleChain};
use hrafn::rules::RuleSet;

hattr::reads! {
    // which files: a project's own values
    BASE: Option<String> = "search.base", search_base;
    RULES: RuleSet = "search.rules", search_rules;
    OFF: bool = "search.off", search_off;
    HISTORY_VECTORS: bool = "search.history-vectors", search_history_vectors;

    // providers and models
    PROVIDERS: Vec<ProviderEntry> = "ai.providers", ai_providers;
    ROLES: Vec<RoleChain> = "ai.roles", ai_roles;
    BUILTIN: bool = "search.builtin", search_builtin;
    RERANK: bool = "search.rerank", search_rerank;
    MODEL_MIRROR: Option<String> = "search.model-mirror", search_model_mirror;

    // the GPU and the power
    GPUS: Option<String> = "search.gpus", search_gpus;
    GPUS_NOTICED: Option<String> = "search.gpus-noticed", search_gpus_noticed;
    NO_GPU: Option<String> = "search.no-gpu", search_no_gpu;
    GPU_BUSY: Option<u32> = "search.gpu-busy", search_gpu_busy;
    BATTERY_GPU: Option<String> = "search.battery-gpu", search_battery_gpu;
    BATTERY_ENGINE: bool = "search.battery-engine", search_battery_engine;
    KEEP_WARM: Option<String> = "search.engine.keep-warm", search_engine_keep_warm;

    // limits
    CPU_LIMIT: Option<u32> = "search.cpu-limit", search_cpu_limit;
    MEMORY_LIMIT: Option<u64> = "search.memory-limit", search_memory_limit;
    VRAM_LIMIT: Option<u64> = "search.vram-limit", search_vram_limit;
    CACHE_CAP: Option<u64> = "search.cache-cap", search_cache_cap;
    FRESH_MS: Option<u64> = "search.fresh-ms", search_fresh_ms;
}

/// What READ gives, for a caller that can say no error: none, and the error is in the log.
pub(crate) fn logged<T, E: std::fmt::Display>(read: Result<T, E>) -> Option<T> {
    read.inspect_err(|e| tracing::error!("search: a setting: {e}"))
        .ok()
}
