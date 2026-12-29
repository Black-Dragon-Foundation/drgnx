//! One ability, `probe`: asks `wasi:filesystem` for the directories that the host opened for it, and answers with their
//! paths. A guest reaches a file only through one of them, so an empty list means that it reaches none.

#![no_main]

use plugin_fixtures::prelude::*;

struct C;

impl ability::Guest for C {
    fn call(_tool: String, _args_json: String) -> Result<String, String> {
        let given: Vec<String> = wasip2::filesystem::preopens::get_directories()
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        Ok(serde_json::json!({ "directories": given }).to_string())
    }
}

impl hook::Guest for C {
    fn run(_point: Point, _input_json: String) -> Result<Verdict, String> {
        Ok(plugin_fixtures::no_hook())
    }
}

plugin_fixtures::export!(C with_types_in plugin_fixtures);
