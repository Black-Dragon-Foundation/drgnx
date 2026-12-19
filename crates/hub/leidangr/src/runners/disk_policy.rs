//! The hub resolves the `disk.*` settings once and sends each runner its policy (runner disk spec §5.4, §5.4.1, §6.2). The
//! parent policy is read with no project scope (the built-in values, the user's file, the machine's file), then the
//! table `disk.machine` for the runner's own name, then it is resolved against the disk's size by
//! `forseti::disk::policy::resolve`. Each project's child policy is read with the project's scope and taken only when its
//! value comes from the `project` or the `project-local` level; it is clamped inside the parent's values.
//!
//! Pure: it reads one settings snapshot and returns the policy and what it changed, as notices.

use forseti::MachineRole;
use forseti::disk::ItemKind;
use forseti::disk::policy::{
    ChildPolicy, DiskPolicy, Notice, OwnerCaps, RawPolicy, Size, clamp_child, class_of,
    hub_defaults, parse_duration, parse_size, resolve,
};
use hattr::disk::{Role, apply, keys, kind_word, style_of};
use serde_json::Value;
use skipan::{Level, Provenance, Scope, SettingsSnapshot};

/// The policy of MACHINE (its disk is T bytes) under PROFILE and the owner's CAPS, from SNAP, with the child policy of
/// each of PROJECTS (project ids) that sets one. Each key the resolver changed or ignored is one notice, and the policy
/// keeps them (`runner disk why` shows them).
pub fn policy_for(
    snap: &SettingsSnapshot,
    machine: &str,
    t: u64,
    role: MachineRole,
    caps: OwnerCaps,
    projects: &[String],
) -> (DiskPolicy, Vec<Notice>) {
    let mut notices = Vec::new();
    let raw = parent_raw(snap, machine, &mut notices);
    let (mut policy, resolved) = resolve(t, role, &raw, caps);
    notices.extend(resolved);
    for project in projects {
        if let Some(child) = child_of(snap, project, &policy, &mut notices) {
            policy.projects.insert(project.clone(), child);
        }
    }
    policy.notices.clone_from(&notices);
    policy.seal();
    (policy, notices)
}

/// The rotation of every backup urdr removes (the nightly copies, the records backups, the update's sets), from the hub's
/// `disk.kinds.store-backup` keys in SNAP (spec §12): the one owner of these numbers is `forseti::disk::policy::rotation`.
pub fn backup_policy(snap: &SettingsSnapshot) -> urdr::graph::backup::Policy {
    let raw = parent_raw(snap, super::disk::HUB_MACHINE, &mut Vec::new());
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
fn parent_raw(snap: &SettingsSnapshot, machine: &str, notices: &mut Vec<Notice>) -> RawPolicy {
    let scope = Scope::default();
    // the hub's own machine starts from the hub's built-in values (its job folders, models, debug runs); the user's
    // keys come over them
    let mut raw = if machine == super::disk::HUB_MACHINE {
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

/// The child policy of PROJECT under PARENT: only the values whose level is `project` or `project-local` count; a key
/// of the parent policy at those levels is ignored; the values that lower are clamped inside the parent's. None when
/// the project sets no child value.
fn child_of(
    snap: &SettingsSnapshot,
    project: &str,
    parent: &DiskPolicy,
    notices: &mut Vec<Notice>,
) -> Option<ChildPolicy> {
    let scope = Scope {
        project: Some(project.to_string()),
        ..Scope::default()
    };
    // the value and the provenance of KEY when a project level sets it
    let at_project = |key: &str| -> Option<(Value, Provenance)> {
        let prov = snap.provenance_in(key, &scope).ok()?;
        if !matches!(prov.level, Level::Project | Level::ProjectLocal) {
            return None;
        }
        let v = snap.value_in(key, &scope).ok()?;
        (!v.is_null()).then_some((v, prov))
    };
    for key in keys().iter().filter(|k| k.role == Role::Parent) {
        if let Some((_, prov)) = at_project(&key.name) {
            notices.push(Notice {
                key: key.name.clone(),
                text: format!(
                    "project {project} sets {} ({prov}): not a child key, ignored",
                    key.name
                ),
            });
        }
    }
    let mut child = ChildPolicy::default();
    let rank = |p: &Provenance| u8::from(p.level == Level::ProjectLocal);
    let share_of = |v: &Value| {
        v.as_str()
            .and_then(|s| parse_size(s).ok())
            .and_then(|s| match s {
                Size::Pct(p) => Some(p / 100.0),
                _ => None,
            })
    };
    for kind in ItemKind::ALL {
        if class_of(kind) != kind || parent.kind(kind).share <= 0.0 {
            continue;
        }
        let own = at_project(&format!("disk.kinds.{}.share", kind_word(kind)));
        let all = at_project("disk.share");
        // one level, two keys: the kind's own wins; two levels: the higher
        let chosen = match (own, all) {
            (Some(o), Some(a)) => Some(if rank(&a.1) > rank(&o.1) { a } else { o }),
            (o, a) => o.or(a),
        };
        if let Some(share) = chosen.and_then(|(v, _)| share_of(&v)) {
            child.share.insert(kind, share);
        }
    }
    for kind in ItemKind::ALL {
        let word = kind_word(kind);
        let key = |f: &str| format!("disk.kinds.{word}.{f}");
        let mut asked = parent.kind(kind);
        let mut set = false;
        let mut provs = Vec::new();
        if let Some((v, p)) = at_project(&key("style")) {
            asked.style = style_of(v.as_str().unwrap_or("value"));
            set = true;
            provs.push(("style", p));
        }
        if let Some((v, p)) = at_project(&key("max"))
            && let Some(bytes) = v
                .as_str()
                .and_then(|s| parse_size(s).ok())
                .and_then(|s| match s {
                    Size::Bytes(b) => Some(b),
                    Size::Pct(p) => Some((parent.total as f64 * p / 100.0) as u64),
                    Size::PlusPct(_) => None,
                })
        {
            asked.max = Some(bytes);
            set = true;
            provs.push(("max", p));
        }
        if let Some((v, p)) = at_project(&key("max-age"))
            && let Some(s) = v.as_str().and_then(|s| parse_duration(s).ok())
        {
            asked.max_age_s = Some(s);
            set = true;
            provs.push(("max-age", p));
        }
        if let Some((v, p)) = at_project(&key("keep-newest"))
            && let Some(n) = v.as_u64().and_then(|n| u32::try_from(n).ok())
        {
            asked.keep_newest = Some(n);
            set = true;
            provs.push(("keep-newest", p));
        }
        if !set {
            continue;
        }
        let (kept, clamped) = clamp_child(&parent.kind(kind), &asked);
        for c in clamped {
            let prov = provs
                .iter()
                .find(|(f, _)| *f == c.key)
                .map(|(_, p)| p.to_string())
                .unwrap_or_default();
            notices.push(Notice {
                key: key(c.key),
                text: format!(
                    "project {project} asked {} ({prov}); {} stands",
                    show(c.key, &c.asked),
                    show(c.key, &c.used)
                ),
            });
        }
        child.kinds.insert(kind, kept);
    }
    (!child.share.is_empty() || !child.kinds.is_empty()).then_some(child)
}

/// A clamped value in words: seconds as days, hours or minutes, bytes as GB, a style in lower case.
fn show(field: &str, v: &str) -> String {
    let n = v.trim_end_matches('s').parse::<u64>().ok();
    match (field, n) {
        ("max-age", Some(s)) if s % 86_400 == 0 => format!("{}d", s / 86_400),
        ("max-age", Some(s)) if s % 3_600 == 0 => format!("{}h", s / 3_600),
        ("max-age", Some(s)) if s % 60 == 0 => format!("{}m", s / 60),
        ("max-age", Some(s)) => format!("{s}s"),
        ("max", Some(b)) => format!("{}GB", b as f64 / 1e9),
        ("style", _) => v.to_lowercase(),
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::disk::ItemKind;
    use forseti::disk::policy::{Style, child_budgets};
    use serde_json::{Value, json};
    use skipan::Level;
    use std::collections::BTreeMap;

    const GB: u64 = 1_000_000_000;
    /// A 2 TB disk: 50 % is a 1 TB total on a dedicated runner.
    const T: u64 = 2_000 * GB;

    fn stack() -> skipan::Settings {
        let s = skipan::Settings::new();
        hattr::disk::define(&s);
        s
    }

    fn seed(s: &skipan::Settings, key: &str, v: Value, level: Level, tag: &str) {
        s.seed(key, v, level, tag).unwrap();
    }

    fn resolve(
        s: &skipan::Settings,
        machine: &str,
        projects: &[&str],
    ) -> (DiskPolicy, Vec<Notice>) {
        let ids: Vec<String> = projects.iter().map(|p| p.to_string()).collect();
        policy_for(
            &s.snapshot(),
            machine,
            T,
            MachineRole::Dedicated,
            OwnerCaps::default(),
            &ids,
        )
    }

    // [D] pure (spec §12): the `disk.kinds.store-backup` keys set the one rotation urdr applies; with none set it is the
    // built-in 7 daily, 4 Sundays, 3 update sets and 5 GiB
    #[test]
    fn one_backup_policy_reads_the_store_backup_keys() {
        let s = stack();
        let built_in = backup_policy(&s.snapshot());
        assert_eq!(
            (
                built_in.daily,
                built_in.weekly,
                built_in.sets,
                built_in.max_bytes
            ),
            (7, 4, 3, 5 << 30)
        );
        assert_eq!(built_in, builtin_backup_policy());
        seed(
            &s,
            "disk.kinds.store-backup.keep-newest",
            json!(3),
            Level::User,
            "",
        );
        seed(
            &s,
            "disk.kinds.store-backup.keep-weekly",
            json!(2),
            Level::User,
            "",
        );
        seed(
            &s,
            "disk.kinds.store-backup.keep-sets",
            json!(1),
            Level::User,
            "",
        );
        seed(
            &s,
            "disk.kinds.store-backup.max",
            json!("2GB"),
            Level::User,
            "",
        );
        let set = backup_policy(&s.snapshot());
        assert_eq!(
            (set.daily, set.weekly, set.sets, set.max_bytes),
            (3, 2, 1, 2 * GB)
        );
    }

    // one key picks its level on its own: a machine file that sets `total` leaves the user file's kind style alone
    #[test]
    fn a_machine_file_total_does_not_erase_a_user_kind_style() {
        let s = stack();
        seed(&s, "disk.kinds.output.style", json!("lru"), Level::User, "");
        seed(&s, "disk.total", json!("40%"), Level::Machine, "");
        let (p, _) = resolve(&s, "desk", &[]);
        assert_eq!(p.kind(ItemKind::Output).style, Style::Lru);
        assert_eq!(p.total, 800 * GB);
    }

    // `disk.machine.<name>` is the most specific scope: a user file's table wins over a machine file's global key, for that
    // machine only
    #[test]
    fn the_machine_table_wins_over_the_global_key() {
        let s = stack();
        seed(&s, "disk.total", json!("40%"), Level::Machine, "");
        seed(
            &s,
            "disk.machine",
            json!({"desktop": {"total": "60%", "kinds": {"artifact": {"style": "lru"}}}}),
            Level::User,
            "",
        );
        let (desktop, _) = resolve(&s, "desktop", &[]);
        assert_eq!(desktop.total, 1_200 * GB);
        assert_eq!(desktop.kind(ItemKind::Artifact).style, Style::Lru);
        let (other, _) = resolve(&s, "laptop", &[]);
        assert_eq!(other.total, 800 * GB);
        assert_eq!(other.kind(ItemKind::Artifact).style, Style::Value);
    }

    // a project-local share is a child of the parent's budget: the project's budget is its share of the kind's
    #[test]
    fn a_project_local_share_is_a_child_of_the_user_budget() {
        let s = stack();
        seed(
            &s,
            "disk.kinds.output.share",
            json!("40%"),
            Level::ProjectLocal,
            "p",
        );
        let (p, notices) = resolve(&s, "desk", &["p", "q"]);
        assert!(notices.is_empty(), "{notices:?}");
        assert!(p.projects.contains_key("p"), "a child policy for p");
        let child = &p.projects["p"];
        assert_eq!(child.share.get(&ItemKind::Output), Some(&0.4));
        assert!(!p.projects.contains_key("q"), "q set nothing");
        let claims: BTreeMap<String, f64> = [("p".to_string(), 0.4)].into();
        let (each, rest) = child_budgets(p.budget(ItemKind::Output), &claims, true, 0.2);
        assert_eq!(each["p"], (p.budget(ItemKind::Output) as f64 * 0.4) as u64);
        assert!(rest > 0);
    }

    // the style `never` takes an item out of every budget: a project may not ask for it
    #[test]
    fn never_is_refused_at_a_project_level() {
        let s = stack();
        seed(
            &s,
            "disk.kinds.output.style",
            json!("never"),
            Level::ProjectLocal,
            "p",
        );
        seed(
            &s,
            "disk.kinds.output.max-age",
            json!("2d"),
            Level::ProjectLocal,
            "p",
        );
        let (p, notices) = resolve(&s, "desk", &["p"]);
        assert!(p.projects.contains_key("p"), "its other key stands");
        assert_ne!(p.projects["p"].kinds[&ItemKind::Output].style, Style::Never);
        assert!(
            notices
                .iter()
                .any(|n| n.key == "disk.kinds.output.style" && n.text.contains("never")),
            "{notices:?}"
        );
    }

    // the project-local file is the user's own, and may hold only child keys: others are ignored, with one notice
    #[test]
    fn a_non_child_key_at_project_local_is_ignored_with_a_notice() {
        let s = stack();
        seed(&s, "disk.total", json!("10%"), Level::ProjectLocal, "p");
        let (p, notices) = resolve(&s, "desk", &["p"]);
        assert_eq!(p.total, 1_000 * GB, "the parent's total stands");
        assert!(!p.projects.contains_key("p"));
        let n: Vec<_> = notices.iter().filter(|n| n.key == "disk.total").collect();
        assert_eq!(n.len(), 1, "{notices:?}");
        assert!(n[0].text.contains("not a child key"), "{}", n[0].text);
    }

    // a value that wins from the user's level is the parent's, not a child's, whatever project is asked for
    #[test]
    fn a_user_level_value_is_never_read_as_a_child() {
        let s = stack();
        seed(
            &s,
            "disk.kinds.output.max-age",
            json!("3d"),
            Level::User,
            "",
        );
        seed(&s, "disk.kinds.output.share", json!("30%"), Level::User, "");
        let (p, notices) = resolve(&s, "desk", &["p"]);
        assert!(p.projects.is_empty(), "{:?}", p.projects);
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(p.kind(ItemKind::Output).max_age_s, Some(3 * 86_400));
        assert_eq!(p.kind(ItemKind::Output).share, 0.3);
    }

    // one level, two shares: the higher level's wins; at one level the kind's key wins over `disk.share`
    #[test]
    fn project_local_share_beats_a_repository_kind_share() {
        let s = stack();
        seed(
            &s,
            "disk.kinds.output.share",
            json!("20%"),
            Level::Project,
            "p",
        );
        seed(&s, "disk.share", json!("40%"), Level::ProjectLocal, "p");
        seed(
            &s,
            "disk.kinds.image.share",
            json!("10%"),
            Level::ProjectLocal,
            "p",
        );
        seed(&s, "disk.share", json!("50%"), Level::ProjectLocal, "q");
        seed(
            &s,
            "disk.kinds.output.share",
            json!("5%"),
            Level::ProjectLocal,
            "q",
        );
        let (p, _) = resolve(&s, "desk", &["p", "q"]);
        assert_eq!(p.projects.len(), 2);
        let (pp, qq) = (&p.projects["p"], &p.projects["q"]);
        // p: the project-local `disk.share` over the repository's kind share
        assert_eq!(pp.share.get(&ItemKind::Output), Some(&0.4));
        // p: the kind's own key at the same level beats `disk.share`
        assert_eq!(pp.share.get(&ItemKind::Image), Some(&0.1));
        // q: at one level the kind's key wins
        assert_eq!(qq.share.get(&ItemKind::Output), Some(&0.05));
        assert_eq!(qq.share.get(&ItemKind::Image), Some(&0.5));
    }

    // a child value above its parent's is clamped to the parent's, and says so
    #[test]
    fn a_child_max_age_above_the_parent_is_clamped_and_named() {
        let s = stack();
        seed(
            &s,
            "disk.kinds.output.max-age",
            json!("14d"),
            Level::User,
            "",
        );
        seed(
            &s,
            "disk.kinds.output.max-age",
            json!("30d"),
            Level::ProjectLocal,
            "p",
        );
        seed(
            &s,
            "disk.kinds.artifact.max-age",
            json!("7d"),
            Level::Project,
            "p",
        );
        let (p, notices) = resolve(&s, "desk", &["p"]);
        assert!(p.projects.contains_key("p"));
        let child = &p.projects["p"];
        assert_eq!(child.kinds[&ItemKind::Output].max_age_s, Some(14 * 86_400));
        // a repository may lower: 7 days under a parent with none stands
        assert_eq!(child.kinds[&ItemKind::Artifact].max_age_s, Some(7 * 86_400));
        assert!(
            notices
                .iter()
                .any(|n| n.key == "disk.kinds.output.max-age" && n.text.contains("14d")),
            "{notices:?}"
        );
    }
}
