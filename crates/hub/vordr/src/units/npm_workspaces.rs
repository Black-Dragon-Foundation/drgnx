//! The `npm-workspaces` reader: the workspaces' `package.json` files. A unit is a workspace package; its deps are the
//! workspace packages it names under any dependency table. The caller expands the root's `workspaces` globs
//! ([`globs`]) into directories and reads each file; this reader is pure.

use serde_json::Value;

use super::Unit;

const TABLES: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

/// The `workspaces` globs of the root `package.json` (the array form, or `{ packages = [..] }`).
pub fn globs(root_json: &str) -> villa::Result<Vec<String>> {
    let v: Value = serde_json::from_str(root_json)
        .map_err(|e| villa::Error::invalid(format!("package.json is not JSON: {e}")))?;
    let list = match &v["workspaces"] {
        Value::Array(a) => a.as_slice(),
        Value::Object(o) => o
            .get("packages")
            .and_then(|p| p.as_array())
            .map_or(&[][..], |p| p.as_slice()),
        _ => &[],
    };
    Ok(list
        .iter()
        .filter_map(|g| g.as_str().map(String::from))
        .collect())
}

/// The units of PACKAGES, each `(dir, package.json text)`. A package with no `name` is skipped.
pub fn read(packages: &[(String, String)]) -> villa::Result<Vec<Unit>> {
    let parsed: Vec<(&str, Value)> = packages
        .iter()
        .map(|(dir, text)| {
            serde_json::from_str(text)
                .map(|v| (dir.as_str(), v))
                .map_err(|e| villa::Error::invalid(format!("{dir}/package.json is not JSON: {e}")))
        })
        .collect::<Result<_, _>>()?;
    let names: Vec<&str> = parsed
        .iter()
        .filter_map(|(_, v)| v["name"].as_str())
        .collect();
    let mut out = vec![];
    for (dir, v) in &parsed {
        let Some(name) = v["name"].as_str() else {
            continue;
        };
        let mut deps: Vec<String> = TABLES
            .iter()
            .filter_map(|t| v[*t].as_object())
            .flat_map(|o| o.keys())
            .filter(|d| names.contains(&d.as_str()) && d.as_str() != name)
            .cloned()
            .collect();
        deps.sort();
        deps.dedup();
        out.push(Unit {
            name: name.to_string(),
            dir: (*dir).to_string(),
            deps,
        });
    }
    Ok(out)
}
