//! The `cargo-metadata` reader: `cargo metadata --no-deps --format-version 1`. A unit is a workspace member; its deps are
//! the members it depends on by path, whether a normal, a dev or a build dependency.

use serde_json::Value;

use super::Unit;

pub fn read(json: &str) -> villa::Result<Vec<Unit>> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| villa::Error::invalid(format!("cargo metadata is not JSON: {e}")))?;
    let root = v["workspace_root"].as_str().unwrap_or("");
    let packages = v["packages"]
        .as_array()
        .ok_or_else(|| villa::Error::invalid("cargo metadata has no `packages`"))?;
    let names: Vec<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();
    let mut out = vec![];
    for p in packages {
        let (Some(name), Some(manifest)) = (p["name"].as_str(), p["manifest_path"].as_str()) else {
            continue;
        };
        let dir = manifest
            .strip_suffix("/Cargo.toml")
            .unwrap_or(manifest)
            .strip_prefix(root)
            .unwrap_or("")
            .trim_start_matches('/');
        let mut deps: Vec<String> = p["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["path"].is_string())
            .filter_map(|d| d["name"].as_str())
            .filter(|d| names.contains(d) && *d != name)
            .map(String::from)
            .collect();
        deps.sort();
        deps.dedup();
        out.push(Unit {
            name: name.to_string(),
            dir: if dir.is_empty() {
                ".".into()
            } else {
                dir.to_string()
            },
            deps,
        });
    }
    Ok(out)
}
