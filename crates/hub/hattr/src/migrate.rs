//! The install migration's reader of the retired `settings.el`: Lisp data in, TOML text out. It is the only huginn
//! reader left in the settings module; it goes when huginn does.
//!
//! The file is `(settings :version 1 (NAME VALUE)…)`. `drgnx-<area>-<rest>` becomes `<area>.<rest>`. A value
//! becomes the JSON of its runtime type: a list that starts with a keyword is a table (its keys without the colon, with
//! `-` as `_`), a list of `(KEY …)` entries is a table by key, any other list is an array, `t` is `true`, and `nil` is
//! what the setting's default says (`false`, `[]`, `{}`, or no entry). A comment above an entry, or after it on its
//! line, stays with it.

use huginn::read::{Limits, read_all};
use huginn::value::{Datum, Node};
use serde_json::{Map, Number, Value, json};

use super::{RUNTIME, Settings, defaults};

/// The areas of a runtime setting's old name.
const AREAS: [&str; 6] = ["agents", "ai", "runners", "sandbox", "search", "recordings"];

/// The shipped lists the defaults file holds besides the settings, as arrays with a key per entry.
const LISTS: [(&str, &str); 3] = [
    ("ai.presets", "id"),
    ("ai.default-roles", "role"),
    ("agents.builtin-profiles", "name"),
];

/// The converted file, and what it left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Converted {
    pub toml: String,
    /// Each entry that is not a runtime setting (or not readable), with why.
    pub skipped: Vec<String>,
}

/// TEXT, a `settings.el` (or the old defaults file), as a `settings.toml`.
pub fn convert_el(text: &str) -> villa::Result<Converted> {
    let nodes = read_all(text.as_bytes(), Limits::default())
        .map_err(|r| villa::Error::invalid(format!("not Lisp data: {}", r.message)))?;
    let [top] = nodes.as_slice() else {
        return Err(villa::Error::invalid("one (settings …) form is expected"));
    };
    let Datum::List(items) = &top.datum else {
        return Err(villa::Error::invalid("(settings …) is expected"));
    };
    if !matches!(items.first().map(|n| &n.datum), Some(Datum::Sym(s)) if s == "settings" || s == "drgnx-settings")
    {
        return Err(villa::Error::invalid("(settings …) is expected"));
    }
    let mut out = String::new();
    let mut skipped = Vec::new();
    let mut i = 1;
    while i < items.len() {
        let node = &items[i];
        i += 1;
        if matches!(&node.datum, Datum::Sym(s) if s.starts_with(':')) {
            i += 1; // `:version 1`
            continue;
        }
        let Datum::List(entry) = &node.datum else {
            skipped.push(format!("line {}: not an entry", line(text, node)));
            continue;
        };
        let (Some(Datum::Sym(name)), 2) = (entry.first().map(|n| &n.datum), entry.len()) else {
            skipped.push(format!("line {}: not (NAME VALUE)", line(text, node)));
            continue;
        };
        let Some(key) = new_name(name) else {
            skipped.push(format!(
                "line {}: {name} is not a setting",
                line(text, node)
            ));
            continue;
        };
        let Some(value) = entry_value(&key, &entry[1]) else {
            continue; // nil, and nothing to say
        };
        for c in comments_above(text, node) {
            out.push_str(&c);
            out.push('\n');
        }
        out.push_str(&format!("{key} = {}", toml_value(&value, 0)));
        if let Some(t) = comment_after(text, node) {
            out.push_str(&format!(" {t}"));
        }
        out.push('\n');
    }
    Ok(Converted { toml: out, skipped })
}

fn line(text: &str, n: &Node) -> usize {
    text[..n.span.start].matches('\n').count() + 1
}

/// The old name `drgnx-search-gpus` as `search.gpus`, when that is a setting (or one of the shipped lists).
fn new_name(old: &str) -> Option<String> {
    let rest = old.strip_prefix("drgnx-")?;
    let (area, rest) = rest.split_once('-')?;
    if !AREAS.contains(&area) {
        return None;
    }
    let key = format!("{area}.{rest}");
    (RUNTIME.iter().any(|s| s.name == key) || LISTS.iter().any(|(k, _)| *k == key)).then_some(key)
}

/// The value of the entry KEY as JSON, or none when it is `nil` and the default has no value to put back.
fn entry_value(key: &str, node: &Node) -> Option<Value> {
    if let Some((_, id)) = LISTS.iter().find(|(k, _)| *k == key) {
        return Some(list_of(key, id, node));
    }
    if key == "ai.roles" {
        return Some(roles(node));
    }
    if matches!(&node.datum, Datum::Sym(s) if s == "nil") {
        return match defaults().json.get(key) {
            Some(Value::Bool(_)) => Some(json!(false)),
            Some(Value::Array(_)) => Some(json!([])),
            Some(Value::Object(_)) => Some(json!({})),
            _ => None,
        };
    }
    json_of(node)
}

/// A shipped list: each `(ID :k v …)` as `{ID_FIELD: ID, k: v, …}`; the roles' chains as for `ai.roles`.
fn list_of(key: &str, id_field: &str, node: &Node) -> Value {
    if key == "ai.default-roles" {
        return roles(node);
    }
    let Datum::List(items) = &node.datum else {
        return json!([]);
    };
    Value::Array(
        items
            .iter()
            .filter_map(|n| {
                let Datum::List(e) = &n.datum else {
                    return None;
                };
                let id = name_of(e.first()?)?;
                let mut m = Map::new();
                m.insert(id_field.to_string(), Value::String(id));
                m.extend(plist(&e[1..]));
                Some(Value::Object(m))
            })
            .collect(),
    )
}

/// `((ROLE (PROVIDER . MODEL) (PROVIDER)…)…)` as `[{role, chain: [{provider, model?}]}]`.
fn roles(node: &Node) -> Value {
    let Datum::List(items) = &node.datum else {
        return json!([]);
    };
    Value::Array(
        items
            .iter()
            .filter_map(|n| {
                let Datum::List(e) = &n.datum else {
                    return None;
                };
                let role = name_of(e.first()?)?;
                let chain: Vec<Value> = e[1..].iter().filter_map(step).collect();
                Some(json!({"role": role, "chain": chain}))
            })
            .collect(),
    )
}

fn step(n: &Node) -> Option<Value> {
    match &n.datum {
        Datum::Cons(head, tail) => {
            let provider = name_of(head.first()?)?;
            match &tail.datum {
                Datum::Str(m) => Some(json!({"provider": provider, "model": m})),
                _ => Some(json!({"provider": provider})),
            }
        }
        Datum::List(e) => {
            let provider = name_of(e.first()?)?;
            match e.get(1).map(|m| &m.datum) {
                Some(Datum::Str(m)) => Some(json!({"provider": provider, "model": m})),
                _ => Some(json!({"provider": provider})),
            }
        }
        _ => None,
    }
}

fn name_of(n: &Node) -> Option<String> {
    match &n.datum {
        Datum::Sym(s) if !s.starts_with(':') && s != "nil" && s != "t" => Some(s.clone()),
        Datum::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn is_keyword(n: &Node) -> bool {
    matches!(&n.datum, Datum::Sym(s) if s.starts_with(':'))
}

/// The pairs of `:key value …`, keys as the wire spells them (no colon, `_` for `-`); a `nil` value is left out.
fn plist(items: &[Node]) -> Map<String, Value> {
    let mut m = Map::new();
    for pair in items.chunks(2) {
        let Datum::Sym(k) = &pair[0].datum else {
            continue;
        };
        let k = k.trim_start_matches(':').replace('-', "_");
        if let Some(v) = pair.get(1).and_then(json_of) {
            m.insert(k, v);
        }
    }
    m
}

/// An entry of a table by key: `(KEY . VALUE)`, `(KEY :k v …)`, `(KEY V)` or `(KEY V W …)`.
fn is_entry(n: &Node) -> bool {
    match &n.datum {
        Datum::List(e) => e.first().and_then(name_of).is_some() && !is_keyword(&e[0]),
        Datum::Cons(head, _) => head.len() == 1 && name_of(&head[0]).is_some(),
        _ => false,
    }
}

fn json_of(n: &Node) -> Option<Value> {
    match &n.datum {
        Datum::Int(i) => Some(json!(i)),
        Datum::Float(f) => Number::from_f64(*f).map(Value::Number),
        Datum::Str(s) => Some(json!(s)),
        Datum::Sym(s) if s == "t" => Some(json!(true)),
        Datum::Sym(s) if s == "nil" => None,
        Datum::Sym(s) => Some(json!(s.trim_start_matches(':'))),
        Datum::Vec(items) => Some(Value::Array(items.iter().filter_map(json_of).collect())),
        Datum::Cons(head, tail) => Some(Value::Array(
            head.iter().chain([&**tail]).filter_map(json_of).collect(),
        )),
        Datum::List(items) if items.is_empty() => Some(json!([])),
        Datum::List(items) if is_keyword(&items[0]) => Some(Value::Object(plist(items))),
        Datum::List(items) if items.iter().all(is_entry) => {
            let mut m = Map::new();
            for e in items {
                match &e.datum {
                    Datum::Cons(head, tail) => {
                        if let (Some(k), Some(v)) = (name_of(&head[0]), json_of(tail)) {
                            m.insert(k, v);
                        }
                    }
                    Datum::List(parts) => {
                        let Some(k) = name_of(&parts[0]) else {
                            continue;
                        };
                        let rest = &parts[1..];
                        let v = match rest {
                            [] => Some(json!(true)),
                            [first, ..] if is_keyword(first) => Some(Value::Object(plist(rest))),
                            [one] => json_of(one),
                            _ => Some(Value::Array(rest.iter().filter_map(json_of).collect())),
                        };
                        if let Some(v) = v {
                            m.insert(k, v);
                        }
                    }
                    _ => {}
                }
            }
            Some(Value::Object(m))
        }
        Datum::List(items) => Some(Value::Array(items.iter().filter_map(json_of).collect())),
    }
}

/// The comment lines directly above NODE, as `# …` lines.
fn comments_above(text: &str, node: &Node) -> Vec<String> {
    let start_of_line = text[..node.span.start].rfind('\n').map_or(0, |i| i + 1);
    let mut found: Vec<String> = Vec::new();
    for l in text[..start_of_line].lines().rev() {
        let t = l.trim_start();
        if !t.starts_with(';') {
            break;
        }
        found.push(format!("# {}", t.trim_start_matches(';').trim()));
    }
    found.reverse();
    found
}

/// The comment after NODE on its last line, as `# …`.
fn comment_after(text: &str, node: &Node) -> Option<String> {
    let rest = &text[node.span.end..];
    let on_line = rest.split('\n').next().unwrap_or_default().trim_start();
    on_line
        .starts_with(';')
        .then(|| format!("# {}", on_line.trim_start_matches(';').trim()))
}

fn bare(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// V as a TOML value: inline tables and arrays.
fn toml_value(v: &Value, depth: usize) -> String {
    match v {
        Value::Null => "\"\"".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => json!(s).to_string(),
        Value::Array(items)
            if depth == 0 && items.iter().any(Value::is_object) && items.len() > 1 =>
        {
            let rows: Vec<String> = items
                .iter()
                .map(|i| format!("  {},", toml_value(i, depth + 1)))
                .collect();
            format!("[\n{}\n]", rows.join("\n"))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|i| toml_value(i, depth + 1))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) if m.is_empty() => "{}".into(),
        Value::Object(m) => format!(
            "{{ {} }}",
            m.iter()
                .map(|(k, v)| {
                    let k = if bare(k) {
                        k.clone()
                    } else {
                        json!(k).to_string()
                    };
                    format!("{k} = {}", toml_value(v, depth + 1))
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// What [`move_user_file`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileMove {
    /// There is no `settings.el` (or it was moved before): nothing to do.
    Nothing,
    /// `settings.el` is now `settings.toml` and the old file is `settings.el.migrated`; SKIPPED are the entries the
    /// converter left out, with why.
    Moved { skipped: Vec<String> },
}

/// The old user file in CONFIG_DIR.
pub const OLD_FILE: &str = "settings.el";
/// Where the old user file is put once it is converted.
pub const MIGRATED_FILE: &str = "settings.el.migrated";

/// Convert CONFIG_DIR's `settings.el` to `settings.toml` and put the old file aside as `settings.el.migrated`. It
/// refuses (the old file stays) when a `settings.toml` is already there with other content, so a user's own TOML is
/// never overwritten; with the same content it only puts the old file aside. A second run finds no `settings.el` and
/// does nothing. Blocking.
pub fn move_user_file(config_dir: &std::path::Path) -> villa::Result<FileMove> {
    let old = config_dir.join(OLD_FILE);
    if !old.exists() {
        return Ok(FileMove::Nothing);
    }
    let text = eitri::read_string(&old, crate::load::MAX_BYTES)
        .map_err(|e| villa::Error::refused(format!("{}: {e}", old.display())))?;
    let made = convert_el(&text)?;
    let new = config_dir.join(crate::load::FILE);
    if new.exists() {
        let have = eitri::read_string(&new, crate::load::MAX_BYTES)
            .map_err(|e| villa::Error::refused(format!("{}: {e}", new.display())))?;
        if have != made.toml {
            return Err(villa::Error::refused(format!(
                "{} is already there and differs from what {} converts to; merge them by hand and move {} aside",
                new.display(),
                old.display(),
                old.display()
            )));
        }
    } else {
        eitri::replace_file_mode(&new, made.toml.as_bytes(), 0o600)
            .map_err(|e| villa::Error::refused(format!("{}: {e}", new.display())))?;
    }
    let aside = config_dir.join(MIGRATED_FILE);
    eitri::rename_file(&old, &aside)
        .map_err(|e| villa::Error::refused(format!("{}: {e}", aside.display())))?;
    Ok(FileMove::Moved {
        skipped: made.skipped,
    })
}

/// The `kv` keys of the store settings that are files now.
pub const ROW_ADOPT: &str = "setting:records-adopt:";
pub const ROW_ONLY_USER_CLOSES: &str = "setting:only-user-closes";

impl Settings {
    /// Write the old work.db `setting:` rows (KEY, VALUE) to their files: `setting:records-adopt:<root>` = `off` to
    /// the project-local file of that folder's project (a folder that is gone keeps its settings by its own path), and
    /// `setting:only-user-closes` to the user level. Returns the keys that landed (or mean nothing now): the caller
    /// deletes only those, so a failed write keeps its row. A second run, with the rows gone, writes nothing.
    /// Blocking.
    pub fn take_old_rows(&self, rows: &[(String, String)]) -> Vec<String> {
        let mut landed = Vec::new();
        for (key, value) in rows {
            let on = matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "t"
            );
            let done = if let Some(root) = key.strip_prefix(ROW_ADOPT) {
                // the row existed only while adoption was off
                self.set_project_local_for_root(
                    std::path::Path::new(root),
                    "records.adopt",
                    json!(false),
                )
                .is_ok()
            } else if key == ROW_ONLY_USER_CLOSES {
                self.set_only_user_closes(on, None).is_ok()
            } else {
                false
            };
            if done {
                landed.push(key.clone());
            }
        }
        landed
    }
}

#[cfg(test)]
mod tests;
