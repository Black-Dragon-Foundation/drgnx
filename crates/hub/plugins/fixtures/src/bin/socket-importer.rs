//! One ability, `probe`: opens a TCP listener through std, so the component imports `wasi:sockets`. The host
//! does not link it, so this component must fail to load. (A guest cannot call `eitri`: its token is a host thread's.)

#![no_main]

use plugin_fixtures::prelude::*;

struct C;

impl ability::Guest for C {
    fn call(_tool: String, _args_json: String) -> Result<String, String> {
        match std::net::TcpListener::bind("127.0.0.1:0") {
            Ok(_) => Ok("listening".to_string()),
            Err(e) => Err(e.to_string()),
        }
    }
}

impl hook::Guest for C {
    fn run(_point: Point, _input_json: String) -> Result<Verdict, String> {
        Ok(plugin_fixtures::no_hook())
    }
}

plugin_fixtures::export!(C with_types_in plugin_fixtures);
