//! The `servers.*` settings: the language servers that the hub runs (docs/guide/servers.md). All of them are the user's:
//! a repository's file sets none of them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// `servers.each.ID`: what the user says about one server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Each {
    /// False: this server never starts.
    pub on: bool,
    /// The program, by its full path, and its arguments; empty: what the pack installed.
    pub command: Vec<String>,
    /// The memory it needs, in MiB, instead of the pack's word.
    pub memory: Option<u64>,
}

impl Default for Each {
    fn default() -> Each {
        Each {
            on: true,
            command: Vec::new(),
            memory: None,
        }
    }
}

/// The values. The default is the shipped one: no server starts until the user allows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Servers {
    /// `servers.here`: servers may run on this machine.
    pub here: bool,
    /// `servers.idle-stop`: the minutes without a use after which a server ends.
    pub idle_stop: u64,
    /// `servers.restarts`: how many times in 10 minutes a server that ended by itself starts again.
    pub restarts: u64,
    /// `servers.wait`: the seconds one question waits for a server that starts.
    pub wait: u64,
    /// `servers.each`: by server id.
    pub each: BTreeMap<String, Each>,
    /// `servers.project-code`: the folders of the projects whose servers may run the project's own code.
    pub project_code: Vec<String>,
}

impl Default for Servers {
    fn default() -> Servers {
        Servers {
            here: false,
            idle_stop: 10,
            restarts: 2,
            wait: 20,
            each: BTreeMap::new(),
            project_code: Vec::new(),
        }
    }
}

/// Whether NAME is a `servers.*` setting.
pub fn is_key(name: &str) -> bool {
    get(name, &Servers::default()).is_some()
}

/// The value of setting NAME in S as JSON; none for another name.
pub fn get(name: &str, s: &Servers) -> Option<Value> {
    Some(match name {
        "servers.here" => json!(s.here),
        "servers.idle-stop" => json!(s.idle_stop),
        "servers.restarts" => json!(s.restarts),
        "servers.wait" => json!(s.wait),
        "servers.each" => json!(s.each),
        "servers.project-code" => json!(s.project_code),
        _ => return None,
    })
}

fn read<T: serde::de::DeserializeOwned>(v: &Value) -> villa::Result<T> {
    T::deserialize(v).map_err(|e| villa::Error::invalid(e.to_string()))
}

/// Setting NAME of S is V now; the error says what V must be.
pub fn set(name: &str, v: &Value, s: &mut Servers) -> villa::Result<()> {
    let positive = |v| match read::<u64>(v)? {
        0 => Err(villa::Error::invalid("at least 1")),
        n => Ok(n),
    };
    match name {
        "servers.here" => s.here = read(v)?,
        "servers.idle-stop" => s.idle_stop = positive(v)?,
        "servers.restarts" => s.restarts = read(v)?,
        "servers.wait" => s.wait = positive(v)?,
        "servers.each" => {
            let each: BTreeMap<String, Each> = read(v)?;
            for (id, e) in &each {
                if e.command
                    .first()
                    .is_some_and(|p| !std::path::Path::new(p).is_absolute())
                {
                    return Err(villa::Error::invalid(format!(
                        "{id}.command: the program is a full path"
                    )));
                }
                if e.memory == Some(0) {
                    return Err(villa::Error::invalid(format!(
                        "{id}.memory: MiB, at least 1"
                    )));
                }
            }
            s.each = each;
        }
        "servers.project-code" => {
            let folders: Vec<String> = read(v)?;
            if folders
                .iter()
                .any(|f| !std::path::Path::new(f).is_absolute())
            {
                return Err(villa::Error::invalid("full paths of project folders"));
            }
            s.project_code = folders;
        }
        other => {
            return Err(villa::Error::invalid(format!(
                "{other} is not a runtime setting"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: no server starts with the shipped values, and a repository's file sets none of them
    #[test]
    fn the_servers_settings_are_the_users_and_off_at_first() {
        let shipped = crate::defaults();
        assert!(shipped.problems.is_empty(), "{:?}", shipped.problems);
        assert_eq!(shipped.values.servers, Servers::default());
        for key in [
            "servers.here",
            "servers.idle-stop",
            "servers.restarts",
            "servers.wait",
            "servers.each",
            "servers.project-code",
        ] {
            assert!(is_key(key), "{key}");
            assert!(
                crate::trust::denied_keys().any(|k| k == key),
                "{key} must be denied to a repository"
            );
        }
    }

    #[test]
    fn a_program_is_a_full_path_and_a_wait_is_not_zero() {
        let mut s = Servers::default();
        let relative = json!({"a": {"command": ["server"]}});
        assert!(set("servers.each", &relative, &mut s).is_err());
        assert!(set("servers.wait", &json!(0), &mut s).is_err());
        set(
            "servers.each",
            &json!({"a": {"command": ["/usr/bin/a"]}}),
            &mut s,
        )
        .unwrap();
        assert!(s.each["a"].on);
    }
}
