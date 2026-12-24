//! `ratatoskr services restart NAME`: the user starts a service of the hub again (docs/develop/hub.md, "Services").

use crate::client::Client;
use runstav::paths::Env;
use serde_json::json;
use std::ffi::OsString;
use std::time::Duration;

/// How long the hub has to answer.
const CALL: Duration = Duration::from_secs(10);

/// What `services` was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServicesCommand {
    /// The service to start again.
    pub restart: String,
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<ServicesCommand> {
    let words: Vec<String> = args
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    match words.as_slice() {
        [sub, name] if sub == "restart" => Ok(ServicesCommand {
            restart: name.clone(),
        }),
        _ => Err(villa::Error::invalid("usage: services restart NAME")),
    }
}

pub fn run(b: &saman::Blocking, env: &Env, cmd: ServicesCommand) -> i32 {
    let name = cmd.restart;
    let asked = Client::user(b, env, Duration::from_secs(5))
        .and_then(|mut c| c.call("services/restart", json!({"service": name}), CALL));
    match asked {
        Ok(kept) if kept == true => {
            annall::out_line(&format!("restarting the {name} service"));
            0
        }
        Ok(_) => {
            annall::err_line(&format!(
                "ratatoskr services: the hub runs no {name} service"
            ));
            1
        }
        Err(e) => {
            annall::err_line(&format!("ratatoskr services: {e}"));
            1
        }
    }
}
