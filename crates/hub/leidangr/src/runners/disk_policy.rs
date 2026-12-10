//! The hub resolves the `disk.*` settings once and sends each runner its policy (runner disk spec §5.4, §5.4.1, §6.2). The
//! parent policy is read with no project scope (the built-in values, the user's file, the machine's file), then the
//! table `disk.machine` for the runner's own name, then it is resolved against the disk's size by
//! `forseti::disk::policy::resolve`. Each project's child policy is read with the project's scope and taken only when its
//! value comes from the `project` or the `project-local` level; it is clamped inside the parent's values.
//!
//! Pure: it reads one settings snapshot and returns the policy and what it changed, as notices.

use forseti::Profile;
use forseti::disk::policy::{DiskPolicy, Notice, OwnerCaps};

/// The policy of MACHINE (its disk is T bytes) under PROFILE and the owner's CAPS, from SNAP, with the child policy of
/// each of PROJECTS (project ids) that sets one. Each key the resolver changed or ignored is one notice.
pub fn policy_for(
    _snap: &skipan::SettingsSnapshot,
    _machine: &str,
    _t: u64,
    _profile: Profile,
    _caps: OwnerCaps,
    _projects: &[String],
) -> (DiskPolicy, Vec<Notice>) {
    (DiskPolicy::default(), Vec::new())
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
            Profile::Dedicated,
            OwnerCaps::default(),
            &ids,
        )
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
