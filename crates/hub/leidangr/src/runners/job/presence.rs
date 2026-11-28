//! Artifact presence (runners rebuild, item 5): the runner owns what it holds. The hub keeps each runner's inventory as
//! live state in the job store: sent whole at the runner's hello ([`Store::hello_inventory`]), then updated by its commit
//! and evict frames ([`Store::committed`], [`Store::evict_on`]). Placement reads it ([`Store::hosts_for`]); the
//! `job_artifact` row keeps the builder and the pins only. A hub whose store was reset learns presence from the hellos,
//! without rebuilding anything.

use super::store::{Store, db};
use forseti::Role;
use std::collections::BTreeSet;

/// MACHINE holds artifact KEY built in ROLE (in the caller's transaction TX).
pub(super) fn hold(
    tx: &urdr::Connection,
    machine: &str,
    key: &str,
    role: Role,
) -> villa::Result<()> {
    tx.execute(
        "insert or ignore into job_presence(machine, key, role) values (?1, ?2, ?3)",
        (machine, key, role.name()),
    )
    .map_err(db)?;
    Ok(())
}

fn role_of(word: &str) -> Role {
    if word == Role::Gate.name() {
        Role::Gate
    } else {
        Role::Author
    }
}

impl Store {
    /// Runner MACHINE's inventory at its hello: HELD is what it holds now, and nothing else (what it no longer holds
    /// leaves the hub's view with this call).
    pub fn hello_inventory(&mut self, machine: &str, held: &[(String, Role)]) -> villa::Result<()> {
        let tx = self.c.unchecked_transaction().map_err(db)?;
        tx.execute("delete from job_presence where machine = ?1", [machine])
            .map_err(db)?;
        for (key, role) in held {
            hold(&tx, machine, key, *role)?;
        }
        tx.commit().map_err(db)
    }

    /// Runner MACHINE committed artifact KEY built in ROLE: it holds it from now.
    pub fn committed(&mut self, machine: &str, key: &str, role: Role) -> villa::Result<()> {
        hold(&self.c, machine, key, role)
    }

    /// Runner MACHINE evicted artifact KEY (whichever role it holds it in): it holds it no more.
    pub fn evict_on(&mut self, machine: &str, key: &str) -> villa::Result<()> {
        self.c
            .execute(
                "delete from job_presence where machine = ?1 and key = ?2",
                [machine, key],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Runner MACHINE evicted the register item ITEM (`forseti::artifact::item_id`): it holds that artifact no more. An
    /// id that is no artifact's changes nothing.
    pub fn evict_item(&mut self, machine: &str, item: &str) -> villa::Result<()> {
        let Some((role, _project, key)) = forseti::artifact::parse_item_id(item) else {
            return Ok(());
        };
        self.c
            .execute(
                "delete from job_presence where machine = ?1 and key = ?2 and role = ?3",
                (machine, key.0.as_str(), role.name()),
            )
            .map_err(db)?;
        Ok(())
    }

    /// What runner MACHINE holds, by key and role.
    pub fn inventory(&self, machine: &str) -> Vec<(String, Role)> {
        let read = || -> villa::Result<Vec<(String, Role)>> {
            let mut st = self
                .c
                .prepare("select key, role from job_presence where machine = ?1 order by key, role")
                .map_err(db)?;
            let rows = st
                .query_map([machine], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(db)?;
            rows.map(|r| {
                let (k, role) = r.map_err(db)?;
                Ok((k, role_of(&role)))
            })
            .collect()
        };
        read().unwrap_or_default()
    }

    /// The machines that hold artifact KEY built in ROLE.
    pub fn holders(&self, key: &str, role: Role) -> BTreeSet<String> {
        let read = || -> villa::Result<BTreeSet<String>> {
            let mut st = self
                .c
                .prepare("select machine from job_presence where key = ?1 and role = ?2")
                .map_err(db)?;
            let rows = st
                .query_map([key, role.name()], |r| r.get::<_, String>(0))
                .map_err(db)?;
            rows.map(|r| r.map_err(db)).collect()
        };
        read().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::phase::Site;
    use super::super::store::Artifact;
    use super::super::testkit::*;
    use super::*;
    use std::collections::BTreeSet;

    fn held(keys: &[&str]) -> Vec<(String, Role)> {
        keys.iter().map(|k| (k.to_string(), Role::Author)).collect()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    // [D] pure (a file): a reset hub has no builder and no row; the runner's hello says what it holds
    #[test]
    fn a_reset_hub_learns_presence_from_the_runners_hello_without_rebuilding() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        assert_eq!(s.artifact("k0", Role::Author), Artifact::Absent);
        s.hello_inventory("r1", &held(&["k0"])).unwrap();
        assert_eq!(
            s.artifact("k0", Role::Author),
            Artifact::Present("r1".into()),
            "present on r1 though no job built it here"
        );
        // a job that uses it runs there or nowhere, with no row of the artifact's in the store
        let user = consumer("xu0", &["k0"]);
        assert_eq!(s.hosts_of(&user), Some(set(&["r1"])));
        s.submit(user, &ctx(100)).unwrap();
        assert!(
            s.apply("xu0", placed(Site::Runner("r2".into()), 1, 110), &ctx(110))
                .is_err(),
            "r2 holds no k0"
        );
        s.apply("xu0", placed(Site::Runner("r1".into()), 1, 111), &ctx(111))
            .unwrap();
    }

    // [D] pure (a file): the runner's frames keep the inventory current; a hello replaces it whole
    #[test]
    fn commit_and_evict_frames_move_presence_and_a_hello_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        s.hello_inventory("r1", &held(&["k0"])).unwrap();
        s.committed("r2", "k0", Role::Author).unwrap();
        let user = consumer("xu0", &["k0"]);
        assert_eq!(s.hosts_of(&user), Some(set(&["r1", "r2"])));
        s.evict_on("r1", "k0").unwrap();
        assert_eq!(s.hosts_of(&user), Some(set(&["r2"])));
        assert_eq!(s.inventory("r2"), held(&["k0"]));
        assert_eq!(s.inventory("r1"), vec![]);
        // r2 says hello again holding something else: k0 is gone from it
        s.hello_inventory("r2", &held(&["k1"])).unwrap();
        assert_eq!(s.inventory("r2"), held(&["k1"]));
        assert_eq!(s.artifact("k0", Role::Author), Artifact::Absent);
        assert_eq!(
            s.artifact("k1", Role::Author),
            Artifact::Present("r2".into())
        );
    }

    // [D] pure (a file): the inventory is the store's, read back after a restart; a gate's consumer never meets an
    // author's build
    #[test]
    fn the_inventory_survives_a_restart_and_keeps_roles_apart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(dir.path());
            s.hello_inventory("r1", &held(&["k0"])).unwrap();
        }
        let s = reload(dir.path());
        assert_eq!(s.inventory("r1"), held(&["k0"]));
        assert_eq!(
            s.artifact("k0", Role::Author),
            Artifact::Present("r1".into())
        );
        assert_eq!(s.artifact("k0", Role::Gate), Artifact::Absent);
        let mut gate = consumer("xg0", &["k0"]);
        gate.spec.role = Role::Gate;
        assert_eq!(s.hosts_of(&gate), None, "an author's build serves no gate");
    }
}
