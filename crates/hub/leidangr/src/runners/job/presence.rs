//! Artifact presence (runners rebuild, item 5): the runner owns what it holds. The hub keeps each runner's inventory as
//! live state in the job store: sent whole at the runner's hello ([`Store::hello_inventory`]), then updated by its commit
//! and evict frames ([`Store::committed`], [`Store::evict_on`]). Placement reads it ([`Store::hosts_for`]); the
//! `job_artifact` row keeps the builder and the pins only. A hub whose store was reset learns presence from the hellos,
//! without rebuilding anything.
//!
//! An artifact is the runner's `(project, role, kind, key)`: the hub keys presence by `(machine, project, key, role)`, so
//! one project's artifact never serves another project's job, whatever its key.

use super::store::{Store, db};
use forseti::Role;
use std::collections::BTreeSet;

/// One artifact a runner holds: the project it was built for, its key and the role it was built in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holding {
    pub project: String,
    pub key: String,
    pub role: Role,
}

/// MACHINE holds artifact KEY of PROJECT built in ROLE (in the caller's transaction TX).
pub(super) fn hold(
    tx: &urdr::Connection,
    machine: &str,
    project: &str,
    key: &str,
    role: Role,
) -> villa::Result<()> {
    tx.execute(
        "insert or ignore into job_presence(machine, project, key, role) values (?1, ?2, ?3, ?4)",
        (machine, project, key, role.name()),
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
    pub fn hello_inventory(&mut self, machine: &str, held: &[Holding]) -> villa::Result<()> {
        let tx = self.c.unchecked_transaction().map_err(db)?;
        tx.execute("delete from job_presence where machine = ?1", [machine])
            .map_err(db)?;
        for h in held {
            hold(&tx, machine, &h.project, &h.key, h.role)?;
        }
        tx.commit().map_err(db)
    }

    /// Runner MACHINE committed artifact KEY of PROJECT built in ROLE: it holds it from now.
    pub fn committed(
        &mut self,
        machine: &str,
        project: &str,
        key: &str,
        role: Role,
    ) -> villa::Result<()> {
        hold(&self.c, machine, project, key, role)
    }

    /// Runner MACHINE evicted artifact KEY of PROJECT (whichever role it holds it in): it holds it no more.
    pub fn evict_on(&mut self, machine: &str, project: &str, key: &str) -> villa::Result<()> {
        self.c
            .execute(
                "delete from job_presence where machine = ?1 and project = ?2 and key = ?3",
                [machine, project, key],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Runner MACHINE evicted the register item ITEM (`forseti::artifact::item_id`): it holds that artifact no more. An
    /// id that is no artifact's changes nothing.
    pub fn evict_item(&mut self, machine: &str, item: &str) -> villa::Result<()> {
        let Some((variant, project, key)) = forseti::artifact::parse_item_id(item) else {
            return Ok(());
        };
        // stub (red run): this table goes with Task 4; a variant reads as the role it was built in
        let role = if variant == forseti::artifact::Variant::Author {
            Role::Author
        } else {
            Role::Gate
        };
        self.c
            .execute(
                "delete from job_presence where machine = ?1 and project = ?2 and key = ?3 and role = ?4",
                (machine, project.as_str(), key.0.as_str(), role.name()),
            )
            .map_err(db)?;
        Ok(())
    }

    /// What runner MACHINE holds, by project, key and role.
    pub fn inventory(&self, machine: &str) -> Vec<Holding> {
        let read = || -> villa::Result<Vec<Holding>> {
            let mut st = self
                .c
                .prepare(
                    "select project, key, role from job_presence where machine = ?1 \
                     order by project, key, role",
                )
                .map_err(db)?;
            let rows = st
                .query_map([machine], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(db)?;
            rows.map(|r| {
                let (project, key, role) = r.map_err(db)?;
                Ok(Holding {
                    project,
                    key,
                    role: role_of(&role),
                })
            })
            .collect()
        };
        read().unwrap_or_default()
    }

    /// The machines that hold artifact KEY of PROJECT built in ROLE.
    pub fn holders(&self, project: &str, key: &str, role: Role) -> BTreeSet<String> {
        let read = || -> villa::Result<BTreeSet<String>> {
            let mut st = self
                .c
                .prepare(
                    "select machine from job_presence where project = ?1 and key = ?2 and role = ?3",
                )
                .map_err(db)?;
            let rows = st
                .query_map([project, key, role.name()], |r| r.get::<_, String>(0))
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

    /// The project of the test jobs (`testkit::job`'s spec).
    fn p0() -> String {
        forseti::ProjectId::default().0
    }

    fn held_in(project: &str, keys: &[&str]) -> Vec<Holding> {
        keys.iter()
            .map(|k| Holding {
                project: project.into(),
                key: k.to_string(),
                role: Role::Author,
            })
            .collect()
    }

    fn held(keys: &[&str]) -> Vec<Holding> {
        held_in(&p0(), keys)
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    // [D] pure (a file): a reset hub has no builder and no row; the runner's hello says what it holds
    #[test]
    fn a_reset_hub_learns_presence_from_the_runners_hello_without_rebuilding() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        assert_eq!(s.artifact(&p0(), "k0", Role::Author), Artifact::Absent);
        s.hello_inventory("r1", &held(&["k0"])).unwrap();
        assert_eq!(
            s.artifact(&p0(), "k0", Role::Author),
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
        s.committed("r2", &p0(), "k0", Role::Author).unwrap();
        let user = consumer("xu0", &["k0"]);
        assert_eq!(s.hosts_of(&user), Some(set(&["r1", "r2"])));
        s.evict_on("r1", &p0(), "k0").unwrap();
        assert_eq!(s.hosts_of(&user), Some(set(&["r2"])));
        assert_eq!(s.inventory("r2"), held(&["k0"]));
        assert_eq!(s.inventory("r1"), vec![]);
        // r2 says hello again holding something else: k0 is gone from it
        s.hello_inventory("r2", &held(&["k1"])).unwrap();
        assert_eq!(s.inventory("r2"), held(&["k1"]));
        assert_eq!(s.artifact(&p0(), "k0", Role::Author), Artifact::Absent);
        assert_eq!(
            s.artifact(&p0(), "k1", Role::Author),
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
            s.artifact(&p0(), "k0", Role::Author),
            Artifact::Present("r1".into())
        );
        assert_eq!(s.artifact(&p0(), "k0", Role::Gate), Artifact::Absent);
        let mut gate = consumer("xg0", &["k0"]);
        gate.spec.role = Role::Gate;
        assert_eq!(s.hosts_of(&gate), None, "an author's build serves no gate");
    }

    // [D] pure (a file; the 7 red fixture rows, 2026-11-30): a runner holds one project's artifact of key K. Another
    // project's job that uses K finds it absent and is placed by nothing it holds; an eviction or a commit of one project
    // leaves the other's presence as it was
    #[test]
    fn one_projects_artifact_never_serves_another_projects_job() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        s.hello_inventory("r1", &held_in("pold", &["k0"])).unwrap();
        assert_eq!(
            s.artifact("pold", "k0", Role::Author),
            Artifact::Present("r1".into())
        );
        assert_eq!(
            s.artifact("pnew", "k0", Role::Author),
            Artifact::Absent,
            "the old project's k0 is no artifact of the new project"
        );
        assert!(s.holders("pnew", "k0", Role::Author).is_empty());
        let mut user = consumer("xu0", &["k0"]);
        user.spec.project = forseti::ProjectId("pnew".into());
        assert_eq!(s.hosts_of(&user), None, "no runner holds pnew's k0");
        // the new project builds its own k0 on r2; evicting the old one on r1 leaves it
        s.committed("r2", "pnew", "k0", Role::Author).unwrap();
        s.evict_on("r1", "pold", "k0").unwrap();
        assert_eq!(s.hosts_of(&user), Some(set(&["r2"])));
        s.committed("r1", "pold", "k0", Role::Author).unwrap();
        s.evict_on("r2", "pold", "k0").unwrap();
        assert_eq!(
            s.hosts_of(&user),
            Some(set(&["r2"])),
            "pold's eviction on r2"
        );
        let mut both = held_in("pold", &["k0"]);
        both.extend(held_in("pnew", &["k0"]));
        s.hello_inventory("r3", &both).unwrap();
        let r3 = s.inventory("r3");
        assert_eq!(r3.len(), 2, "one key held for two projects: {r3:?}");
        assert!(both.iter().all(|h| r3.contains(h)), "{r3:?}");
    }
}
