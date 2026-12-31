//! The disk settings, `disk.*` (runner disk spec §5.4): one `skipan` key per field, so a machine file that sets `total`
//! does not erase a user file's `disk.kinds.output.style` (each key picks its level on its own). The kinds are the fixed
//! set of `forseti::disk::ItemKind`, so `disk.kinds.<kind>.<field>` are defined keys too; `disk.machine` is one table
//! (by machine name) of kind `Value`.
//!
//! This module defines the keys and checks one value each. The rules that join several keys (the floors in order, the
//! shares adding up) and the child shares of projects are the resolver's (`leidangr::runners::disk_policy`).
//!
//! What a project level may set (§5.4.1): at the `project` level (the repository's `.drgnx/settings.toml`) only the keys
//! that lower (`max`, `max-age`, `keep-newest`, `style` of a kind, [`Role::Lowering`]); every other `disk.*` key is
//! denied by a [`Rule::Deny`], with one notice. A share ([`Role::Share`]) comes only from the user's own files (the user,
//! 2026-12-06, Q6 option b). The `project-local` level has no rules; the resolver ignores a key there that is no child
//! key.

use std::sync::{Arc, OnceLock};

use forseti::disk::policy::{
    Check, Notice, RawPolicy, Size, Style, class_of, hub_defaults, parse_duration, parse_size,
};
use forseti::disk::{HUB_MACHINE, ItemKind};
use serde_json::Value;
use skipan::{FactKind, Facts, Kind, Level, Merge, Options, Reach, Rule, Scope, SettingsSnapshot};

/// Who may set a key at a project level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The parent policy: the user's and the machine's own files only.
    Parent,
    /// A child key that lowers: a repository may set it too.
    Lowering,
    /// A child share: only a user's own file, `project-local` included.
    Share,
}

/// What a key's value looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `N%`, `NGB` or `NGiB`; `auto` too when AUTO.
    Size { auto: bool },
    /// `N%`, `+N%`, `NGB` or `NGiB`.
    SizeOrPlus,
    /// `N%` (0 to 100).
    Pct,
    /// `Ns`, `Nm`, `Nh` or `Nd`.
    Duration,
    /// `value`, `lru` or `never`.
    Style,
    /// A whole number of at least one.
    Count,
    /// A whole number of at least two.
    Layers,
    /// A number of at least zero.
    Number,
    /// `auto`, `events` or a time.
    CheckEvery,
    /// A list of paths.
    Paths,
    /// A table of tables.
    Machines,
}

/// One defined key.
#[derive(Clone, Debug)]
pub struct Setting {
    /// `disk.stop-floor`, `disk.kinds.output.style`.
    pub name: String,
    pub role: Role,
    shape: Shape,
    /// What the key is, for `settings/explain` and the guide.
    pub doc: String,
}

/// The kind's word in a key: the kind's own name (`output` is the pool of finished outputs).
pub fn kind_word(k: ItemKind) -> &'static str {
    k.name()
}

/// The top-level keys: name, role, shape, doc.
const TOP: &[(&str, Role, Shape, &str)] = &[
    (
        "stop-floor",
        Role::Parent,
        Shape::Size { auto: false },
        "Below this much free (a share of the disk, or a size), running jobs stop and everything not in use goes.",
    ),
    (
        "clean-below",
        Role::Parent,
        Shape::Size { auto: false },
        "Below this much free, cleanup starts.",
    ),
    (
        "clean-to",
        Role::Parent,
        Shape::SizeOrPlus,
        "Cleanup that started goes on until this much is free (`+4%`: clean-below plus 4 % of the disk).",
    ),
    (
        "total",
        Role::Parent,
        Shape::Size { auto: true },
        "What drgnx may keep on the machine; `auto`: half of a dedicated runner's disk, a quarter of a shared machine's.",
    ),
    (
        "reserve",
        Role::Parent,
        Shape::Size { auto: true },
        "Cleanup that keeps a share never takes drgnx below this; `auto`: the lower of 5 % of the disk and a quarter of `total`.",
    ),
    (
        "share-copy-cap",
        Role::Parent,
        Shape::Size { auto: false },
        "Where the file system neither clones nor overlays, a new output folder is a plain copy only up to this size; a bigger one starts empty (default 2 GiB).",
    ),
    (
        "stack-max",
        Role::Parent,
        Shape::Layers,
        "The most layers of a build's result; a result of this many is joined into one flat folder of links, so the layers of older builds can go (default 8, 2 or more; the file system may allow fewer).",
    ),
    (
        "report-paths",
        Role::Parent,
        Shape::Paths,
        "Paths outside drgnx's folders to size and show, never to remove.",
    ),
    (
        "max-removals",
        Role::Parent,
        Shape::Count,
        "The most items one pass removes.",
    ),
    (
        "max-pass",
        Role::Parent,
        Shape::Duration,
        "The longest one pass runs.",
    ),
    (
        "pace-io",
        Role::Parent,
        Shape::Pct,
        "A removal waits while the disk's IO is busy above this share.",
    ),
    (
        "pace-max",
        Role::Parent,
        Shape::Duration,
        "The longest one removal waits for the IO.",
    ),
    (
        "idle-delay",
        Role::Parent,
        Shape::Duration,
        "How long the machine must be idle before the idle steps of a pass run.",
    ),
    (
        "check",
        Role::Parent,
        Shape::CheckEvery,
        "How often the free space is read for writers outside drgnx: `auto` (1 to 30 minutes by the fill rate), a time, or `events`.",
    ),
    (
        "first-check",
        Role::Parent,
        Shape::Duration,
        "The first free-space check after a runner starts (default 60 s).",
    ),
    (
        "measure-budget",
        Role::Parent,
        Shape::Duration,
        "How long one look may spend sizing new items; it sizes one item at least (default 5 s).",
    ),
    (
        "foreign-budget",
        Role::Parent,
        Shape::Duration,
        "How long a report may spend sizing the `report-paths` (default 5 s).",
    ),
    (
        "keep-uncollected",
        Role::Parent,
        Shape::Duration,
        "A job folder the hub has not collected stays this long.",
    ),
    (
        "unset-floor",
        Role::Parent,
        Shape::Pct,
        "The share of a kind's budget kept for projects that set no share.",
    ),
    (
        "share",
        Role::Share,
        Shape::Pct,
        "A project's child share of every kind's budget (a project's own file).",
    ),
    (
        "machine",
        Role::Parent,
        Shape::Machines,
        "A table by machine name: the keys above, and `kinds`, for one machine.",
    ),
];

/// The fields of a kind: name, role, shape, doc.
const KIND: &[(&str, Role, Shape, &str)] = &[
    (
        "style",
        Role::Lowering,
        Shape::Style,
        "The order in which the kind's items go: `value`, `lru` or `never`.",
    ),
    (
        "max",
        Role::Lowering,
        Shape::Size { auto: false },
        "A hard cap on the kind (a share of `total`, or a size).",
    ),
    (
        "max-age",
        Role::Lowering,
        Shape::Duration,
        "An item unused this long goes, at any free space.",
    ),
    (
        "keep-newest",
        Role::Lowering,
        Shape::Count,
        "The newest this many of a name never go by budget or value.",
    ),
    (
        "keep",
        Role::Parent,
        Shape::Duration,
        "An item goes this long after its owner ends it.",
    ),
    (
        "min-age",
        Role::Parent,
        Shape::Duration,
        "An item never goes within this long of its last use, except at the stop floor.",
    ),
    (
        "half-life",
        Role::Parent,
        Shape::Duration,
        "How fast the uses of an item count less.",
    ),
    (
        "cost-prior",
        Role::Parent,
        Shape::Number,
        "CPU-seconds per gigabyte until a cost is measured.",
    ),
];

/// Every `disk.*` key, in a stable order.
pub fn keys() -> &'static [Setting] {
    static KEYS: OnceLock<Vec<Setting>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut out: Vec<Setting> = TOP
            .iter()
            .map(|(n, role, shape, doc)| Setting {
                name: format!("disk.{n}"),
                role: *role,
                shape: *shape,
                doc: (*doc).to_string(),
            })
            .collect();
        for k in ItemKind::ALL {
            let w = kind_word(k);
            for (n, role, shape, doc) in KIND {
                out.push(Setting {
                    name: format!("disk.kinds.{w}.{n}"),
                    role: *role,
                    shape: *shape,
                    doc: (*doc).to_string(),
                });
            }
            // a share belongs to the kind that stands for its budget class
            if class_of(k) == k {
                out.push(Setting {
                    name: format!("disk.kinds.{w}.share"),
                    role: Role::Share,
                    shape: Shape::Pct,
                    doc: "The kind's soft share of `total` (a project's file: its child share of it).".into(),
                });
            }
        }
        // the backups' rotation (urdr applies it): `keep-newest` is the daily copies, these two the rest of it
        let backup = kind_word(ItemKind::StoreBackup);
        out.push(Setting {
            name: format!("disk.kinds.{backup}.keep-weekly"),
            role: Role::Parent,
            shape: Shape::Count,
            doc: "The Sundays whose backup copy stays, besides the newest daily ones (`keep-newest`).".into(),
        });
        out.push(Setting {
            name: format!("disk.kinds.{backup}.keep-sets"),
            role: Role::Parent,
            shape: Shape::Count,
            doc: "The update's backup sets that stay (`max` caps what they use together).".into(),
        });
        out
    })
}

/// Whether NAME is a `disk.*` key this module defines.
pub fn is_key(name: &str) -> bool {
    keys().iter().any(|k| k.name == name)
}

/// The role of key NAME (none: no such key).
pub fn role_of(name: &str) -> Option<Role> {
    keys().iter().find(|k| k.name == name).map(|k| k.role)
}

/// The key of the old output pool's folder count. It does nothing; it is read for one more install, so that a file that has it
/// gets a line that names it.
pub const OLD_MAX_FOLDERS: &str = "disk.kinds.output.max-folders";

/// Defines every `disk.*` key on STACK, each a value of any shape checked by its own decoder. Unset is `null`: the
/// built-in values live in `forseti::disk::policy::resolve`, which scales them to the disk.
pub fn define(stack: &skipan::Settings) {
    let own = keys().iter().map(|k| (k.name.as_str(), k.shape));
    for (name, shape) in own.chain([(OLD_MAX_FOLDERS, Shape::Count)]) {
        stack
            .define_with(
                name,
                Kind::Value,
                Value::Null,
                Options {
                    merge: Merge::Replace,
                    on_error: skipan::OnError::Strict,
                    decoder: Some(Arc::new(move |v| check(shape, v))),
                },
            )
            .expect("a disk setting defines");
    }
    for k in keys() {
        stack
            .set_facts(&k.name, facts_of(k))
            .expect("a disk setting takes its facts");
    }
}

/// What key K says to the settings page: its title is made of the key's own words (`disk.kinds.output.max-age` is
/// "Disk, output: max age").
fn facts_of(k: &Setting) -> Facts {
    let rest = k.name.trim_start_matches("disk.");
    let title = match rest.strip_prefix("kinds.").and_then(|r| r.split_once('.')) {
        Some((kind, field)) => format!(
            "Disk, {}: {}",
            kind.replace('-', " "),
            field.replace('-', " ")
        ),
        None => format!("Disk: {}", rest.replace('-', " ")),
    };
    let kind = match k.shape {
        Shape::Count | Shape::Layers => FactKind::Int,
        Shape::Number => FactKind::Float,
        Shape::Paths => FactKind::List,
        Shape::Machines => FactKind::Table,
        Shape::Size { .. }
        | Shape::SizeOrPlus
        | Shape::Pct
        | Shape::Duration
        | Shape::Style
        | Shape::CheckEvery => FactKind::Str,
    };
    let choices = match k.shape {
        Shape::Style => [
            ("value", "Value"),
            ("lru", "Least recently used"),
            ("never", "Never"),
        ]
        .map(|(v, w)| (v.to_owned(), w.to_owned()))
        .to_vec(),
        _ => Vec::new(),
    };
    Facts {
        title,
        group: "Storage".to_owned(),
        words: "disk space cleanup".to_owned(),
        unit: String::new(),
        choices,
        reach: match k.role {
            Role::Lowering => Reach::Project,
            Role::Parent | Role::Share => Reach::App,
        },
        doc: k.doc.clone(),
        min: None,
        max: None,
        kind,
    }
}

/// The rules of the `project` level for the disk keys: every key a repository may not set is denied (a share, and each
/// key of the parent policy).
pub fn rules() -> Vec<Rule> {
    keys()
        .iter()
        .filter(|k| k.role != Role::Lowering)
        .map(|k| Rule::Deny(k.name.clone()))
        .collect()
}

/// The kind whose word in a key is WORD.
pub fn kind_of_word(word: &str) -> Option<ItemKind> {
    ItemKind::ALL.into_iter().find(|k| kind_word(*k) == word)
}

/// Sets the field of RAW that key NAME (the key without `disk.`: `stop-floor`, `kinds.output.max-age`) stands for to
/// V, which its own decoder checks first. `null` is unset and changes nothing; a key that is no field of the policy
/// (`share`, `machine`, `report-paths`) changes nothing either.
pub fn apply(raw: &mut RawPolicy, name: &str, v: &Value) -> villa::Result<()> {
    if v.is_null() {
        return Ok(());
    }
    let key = format!("disk.{name}");
    let setting = keys()
        .iter()
        .find(|k| k.name == key)
        .ok_or_else(|| bad(&format!("`{key}` is not a disk setting")))?;
    check(setting.shape, v)?;
    let secs = |v: &Value| parse_duration(text(v)?);
    let size = |v: &Value| parse_size(text(v)?);
    let auto = |v: &Value| -> villa::Result<Option<Size>> {
        match text(v)? {
            "auto" => Ok(None),
            s => parse_size(s).map(Some),
        }
    };
    let parts: Vec<&str> = name.split('.').collect();
    match parts.as_slice() {
        ["stop-floor"] => raw.stop_floor = Some(size(v)?),
        ["clean-below"] => raw.clean_below = Some(size(v)?),
        ["clean-to"] => raw.clean_to = Some(size(v)?),
        ["total"] => raw.total = auto(v)?,
        ["reserve"] => raw.reserve = auto(v)?,
        ["share-copy-cap"] => raw.share_copy_cap = Some(size(v)?),
        ["stack-max"] => raw.stack_max = v.as_u64().and_then(|n| u32::try_from(n).ok()),
        ["max-removals"] => raw.max_removals = v.as_u64().and_then(|n| u32::try_from(n).ok()),
        ["max-pass"] => raw.max_pass_s = Some(secs(v)?),
        ["pace-io"] => raw.pace_io_pct = Some(pct_of(text(v)?)?),
        ["pace-max"] => raw.pace_max_s = Some(secs(v)?),
        ["idle-delay"] => raw.idle_delay_s = Some(secs(v)?),
        ["first-check"] => raw.first_check_s = Some(secs(v)?),
        ["measure-budget"] => raw.measure_budget_s = Some(secs(v)?),
        ["foreign-budget"] => raw.foreign_budget_s = Some(secs(v)?),
        ["keep-uncollected"] => raw.keep_uncollected_s = Some(secs(v)?),
        ["unset-floor"] => raw.unset_floor = Some(pct_of(text(v)?)? / 100.0),
        ["report-paths"] => {
            raw.report_paths = v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect();
        }
        ["check"] => {
            raw.check = Some(match text(v)? {
                "auto" => Check::Auto,
                "events" => Check::Events,
                other => Check::Every(parse_duration(other)?),
            })
        }
        ["kinds", word, field] => {
            let kind = kind_of_word(word).ok_or_else(|| bad(&format!("`{word}` is no kind")))?;
            if *field == "keep-weekly" {
                raw.keep_weekly = v.as_u64().and_then(|n| u32::try_from(n).ok());
                return Ok(());
            }
            if *field == "keep-sets" {
                raw.keep_sets = v.as_u64().and_then(|n| u32::try_from(n).ok());
                return Ok(());
            }
            let k = raw.kinds.entry(kind).or_default();
            match *field {
                "style" => k.style = Some(style_of(text(v)?)),
                "max" => k.max = Some(size(v)?),
                "max-age" => k.max_age_s = Some(secs(v)?),
                "keep-newest" => k.keep_newest = v.as_u64().and_then(|n| u32::try_from(n).ok()),
                "keep" => k.keep_s = Some(secs(v)?),
                "min-age" => k.min_age_s = Some(secs(v)?),
                "half-life" => k.half_life_s = Some(secs(v)?),
                "cost-prior" => k.cost_prior = v.as_f64(),
                "share" => k.share = Some(pct_of(text(v)?)? / 100.0),
                _ => {}
            }
        }
        _ => {}
    }
    Ok(())
}

fn bad(what: &str) -> villa::Error {
    villa::Error::invalid(what.to_string())
}

fn text(v: &Value) -> villa::Result<&str> {
    v.as_str()
        .ok_or_else(|| bad("write it as text in quotes, such as \"20%\""))
}

fn pct_of(s: &str) -> villa::Result<f64> {
    match parse_size(s)? {
        Size::Pct(p) => Ok(p),
        _ => Err(bad(&format!("{s:?} is not a share: write 20%"))),
    }
}

/// Checks one value of shape SHAPE; `null` is unset.
fn check(shape: Shape, v: &Value) -> villa::Result<()> {
    if v.is_null() {
        return Ok(());
    }
    match shape {
        Shape::Size { auto } => {
            let s = text(v)?;
            if auto && s == "auto" {
                return Ok(());
            }
            match parse_size(s)? {
                Size::PlusPct(_) => {
                    Err(bad(&format!("{s:?} is not a size: `+N%` is for clean-to")))
                }
                _ => Ok(()),
            }
        }
        Shape::SizeOrPlus => parse_size(text(v)?).map(|_| ()),
        Shape::Pct => pct_of(text(v)?).map(|_| ()),
        Shape::Duration => parse_duration(text(v)?).map(|_| ()),
        Shape::Style => match text(v)? {
            "value" | "lru" | "never" => Ok(()),
            other => Err(bad(&format!(
                "{other:?} is not a style: write value, lru or never"
            ))),
        },
        Shape::Count => match v.as_u64() {
            Some(n) if n >= 1 && u32::try_from(n).is_ok() => Ok(()),
            _ => Err(bad("write a whole number, 1 or more")),
        },
        Shape::Layers => match v.as_u64() {
            Some(n) if n >= 2 && u32::try_from(n).is_ok() => Ok(()),
            _ => Err(bad(
                "write a whole number, 2 or more: one layer is flat already",
            )),
        },
        Shape::Number => match v.as_f64() {
            Some(n) if n >= 0.0 && n.is_finite() => Ok(()),
            _ => Err(bad("write a number, 0 or more")),
        },
        Shape::CheckEvery => match text(v)? {
            "auto" | "events" => Ok(()),
            other => parse_duration(other).map(|_| ()),
        },
        Shape::Paths => match v.as_array() {
            Some(list) if list.iter().all(Value::is_string) => Ok(()),
            _ => Err(bad("write a list of paths in quotes")),
        },
        Shape::Machines => {
            let Some(machines) = v.as_object() else {
                return Err(bad("write a table by machine name"));
            };
            for (name, table) in machines {
                if !table.is_object() {
                    return Err(bad(&format!("`{name}` is not a table of disk settings")));
                }
            }
            Ok(())
        }
    }
}

/// The style of VALUE, already checked (`value` when unknown).
pub fn style_of(v: &str) -> Style {
    match v {
        "lru" => Style::Lru,
        "never" => Style::Never,
        _ => Style::Value,
    }
}

/// The rotation of every backup urdr removes (the nightly copies, the records backups, the update's sets), from the hub's
/// `disk.kinds.store-backup` keys in SNAP (spec §12): the one owner of these numbers is `forseti::disk::policy::rotation`.
pub fn backup_policy(snap: &SettingsSnapshot) -> urdr::graph::backup::Policy {
    let raw = parent_raw(snap, HUB_MACHINE, &mut Vec::new());
    rotation_of(&raw)
}

/// The rotation with no setting: the built-in numbers, for a caller with no settings (the update, while the hub is
/// stopped).
pub fn builtin_backup_policy() -> urdr::graph::backup::Policy {
    rotation_of(&RawPolicy::default())
}

fn rotation_of(raw: &RawPolicy) -> urdr::graph::backup::Policy {
    let r = forseti::disk::policy::rotation(raw);
    urdr::graph::backup::Policy {
        daily: r.daily,
        weekly: r.weekly,
        sets: r.sets,
        max_bytes: r.max_bytes,
    }
}

/// The parent policy as the settings give it, with no project scope: each key at its own level, then the table of
/// MACHINE in `disk.machine` over them.
pub fn parent_raw(snap: &SettingsSnapshot, machine: &str, notices: &mut Vec<Notice>) -> RawPolicy {
    let scope = Scope::default();
    // the hub's own machine starts from the hub's built-in values (its job folders, models, debug runs); the user's
    // keys come over them
    let mut raw = if machine == HUB_MACHINE {
        hub_defaults()
    } else {
        RawPolicy::default()
    };
    for key in keys() {
        if key.name == "disk.share" || key.name == "disk.machine" {
            continue;
        }
        let Ok(prov) = snap.provenance_in(&key.name, &scope) else {
            continue;
        };
        if prov.level == Level::BuiltIn {
            continue;
        }
        let Ok(v) = snap.value_in(&key.name, &scope) else {
            continue;
        };
        let name = key.name.trim_start_matches("disk.");
        match apply(&mut raw, name, &v) {
            Ok(()) => {
                if !v.is_null() {
                    raw.from.insert(key.name.clone(), prov.to_string());
                }
            }
            Err(e) => notices.push(Notice {
                key: key.name.clone(),
                text: format!("{e} ({prov}); the built-in value stands"),
            }),
        }
    }
    machine_table(snap, machine, &mut raw, notices);
    raw
}

/// The table `disk.machine.<MACHINE>` over RAW: the most specific scope.
fn machine_table(
    snap: &SettingsSnapshot,
    machine: &str,
    raw: &mut RawPolicy,
    notices: &mut Vec<Notice>,
) {
    let scope = Scope::default();
    let Ok(all) = snap.value_in("disk.machine", &scope) else {
        return;
    };
    let Some(table) = all.get(machine).and_then(Value::as_object) else {
        return;
    };
    let prov = snap
        .provenance_in("disk.machine", &scope)
        .map(|p| format!("{p}, machine {machine}"))
        .unwrap_or_default();
    let mut set = |name: String, v: &Value| match apply(raw, &name, v) {
        Ok(()) => {
            if !v.is_null() {
                raw.from.insert(format!("disk.{name}"), prov.clone());
            }
        }
        Err(e) => notices.push(Notice {
            key: format!("disk.machine.{machine}.{name}"),
            text: format!("{e} ({prov}); the other value stands"),
        }),
    };
    for (name, v) in table {
        if name == "kinds" {
            for (word, fields) in v.as_object().into_iter().flatten() {
                for (field, v) in fields.as_object().into_iter().flatten() {
                    set(format!("kinds.{word}.{field}"), v);
                }
            }
        } else {
            set(name.clone(), v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use skipan::Level;

    fn stack() -> skipan::Settings {
        let s = skipan::Settings::new();
        define(&s);
        s
    }

    #[test]
    fn every_kind_has_its_fields_and_the_shares_belong_to_the_budget_classes() {
        let names: Vec<&str> = keys().iter().map(|k| k.name.as_str()).collect();
        for k in ItemKind::ALL {
            let w = kind_word(k);
            assert!(
                names.contains(&format!("disk.kinds.{w}.style").as_str()),
                "{w}"
            );
            assert_eq!(
                names.contains(&format!("disk.kinds.{w}.share").as_str()),
                class_of(k) == k,
                "{w}"
            );
        }
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "a key is defined twice");
    }

    #[test]
    fn a_bad_value_is_refused_by_its_own_key() {
        let s = stack();
        let snap = s.snapshot();
        assert!(
            snap.value_in("disk.stop-floor", &Default::default())
                .unwrap()
                .is_null()
        );
        for (key, good, bad) in [
            ("disk.stop-floor", json!("2%"), json!("2 percent")),
            ("disk.clean-to", json!("+4%"), json!("+4")),
            ("disk.total", json!("auto"), json!("lots")),
            ("disk.max-removals", json!(64), json!(0)),
            ("disk.max-pass", json!("60s"), json!("a minute")),
            ("disk.check", json!("events"), json!("sometimes")),
            ("disk.kinds.output.style", json!("lru"), json!("newest")),
            ("disk.kinds.image.keep-newest", json!(2), json!(-1)),
            ("disk.kinds.cache.cost-prior", json!(600), json!("high")),
            ("disk.share", json!("40%"), json!("140%")),
            (
                "disk.machine",
                json!({"desktop": {"total": "60%"}}),
                json!("desktop"),
            ),
        ] {
            let key = keys().iter().find(|k| k.name == key).unwrap();
            assert!(check(key.shape, &good).is_ok(), "{} {good}", key.name);
            assert!(check(key.shape, &bad).is_err(), "{} {bad}", key.name);
        }
    }

    // one layer is flat already: a depth of 1 has no layer for the next build, and 0 says nothing
    #[test]
    fn the_depth_of_a_result_is_two_or_more() {
        let key = keys().iter().find(|k| k.name == "disk.stack-max").unwrap();
        for good in [2, 8, 64] {
            assert!(check(key.shape, &json!(good)).is_ok(), "{good}");
        }
        for bad in [json!(1), json!(0), json!(-8), json!(2.5), json!("8")] {
            let said = check(key.shape, &bad).map_err(|e| e.to_string());
            let refused = said.as_ref().is_err_and(|e| e.contains("2 or more"));
            assert!(refused, "{bad}: {said:?}");
        }
        let mut raw = RawPolicy::default();
        apply(&mut raw, "stack-max", &json!(4)).unwrap();
        assert_eq!(raw.stack_max, Some(4));
    }

    // an agent's `settings_change` may not set what a repository may not: the disk budget is the user's
    #[test]
    fn every_disk_key_is_on_norns_agent_deny_list() {
        for k in keys() {
            assert!(norn::options::deny::is_denied(&k.name), "{}", k.name);
        }
    }

    #[test]
    fn a_total_is_not_a_plus_size() {
        let key = keys().iter().find(|k| k.name == "disk.total").unwrap();
        assert!(check(key.shape, &json!("+4%")).is_err());
    }

    #[test]
    fn the_project_level_takes_only_the_lowering_keys() {
        let denied: Vec<String> = rules()
            .into_iter()
            .map(|r| match r {
                Rule::Deny(k) => k,
                other => panic!("{other:?}"),
            })
            .collect();
        for k in keys() {
            assert_eq!(
                denied.contains(&k.name),
                k.role != Role::Lowering,
                "{}",
                k.name
            );
        }
        // a lowering key has the four names of the spec's table
        let lowering: Vec<&str> = keys()
            .iter()
            .filter(|k| k.role == Role::Lowering)
            .map(|k| k.name.rsplit('.').next().unwrap())
            .collect();
        for n in ["style", "max", "max-age", "keep-newest"] {
            assert!(lowering.contains(&n), "{n}");
        }
        assert!(!lowering.contains(&"share"));
    }

    #[test]
    fn a_seeded_value_reads_back_at_its_level() {
        let s = stack();
        s.seed("disk.stop-floor", json!("3%"), Level::User, "")
            .unwrap();
        let snap = s.snapshot();
        let (v, level) = (
            snap.value_in("disk.stop-floor", &Default::default())
                .unwrap(),
            snap.provenance("disk.stop-floor").unwrap().level,
        );
        assert_eq!((v, level), (json!("3%"), Level::User));
    }
}
