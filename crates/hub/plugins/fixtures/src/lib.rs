//! The `drgnx:agent-tools` bindings, shared by the fixtures. Each binary implements `ability::Guest` and
//! `hook::Guest` on a type of its own and exports it with `plugin_fixtures::export!`.

wit_bindgen::generate!({
    path: "../../brokkr/wit",
    world: "drgnx:agent-tools/plugin",
    pub_export_macro: true,
    default_bindings_module: "plugin_fixtures",
});

pub mod prelude {
    pub use super::drgnx::agent_tools::host;
    pub use super::drgnx::agent_tools::types::{Header, Level, Point, Verdict};
    pub use super::exports::drgnx::agent_tools::{ability, hook};
}

/// The refusal of a fixture that has no abilities (the world has both interfaces): the error text of its `call`.
pub fn no_ability(tool: &str) -> String {
    format!("no ability {tool}")
}

/// The verdict of a fixture that has no hook: its `run` answers `Ok` of it.
pub fn no_hook() -> prelude::Verdict {
    prelude::Verdict::Allow
}

/// An argument of a call, from the JSON the host passed.
pub fn arg(args_json: &str, key: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(args_json)
        .ok()?
        .get(key)
        .cloned()
}
